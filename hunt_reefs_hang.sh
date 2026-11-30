#!/usr/bin/env bash
# Repeat the x-kernel CI unit-test stage until the I/O-pressure hang reproduces
# (tee_kernel::tee::tee_ree_fs::tests_tee_ree_fs::test_ree_fs_primitive_operations
# stalls, CI shows "Unit test timed out after 960s" + UNITTEST_STUCK), then keep the
# artifacts of that run -- including the stuck task backtraces and kernel.debug.elf.
#
# Thin single-instance wrapper around the SAME command CI uses:
#   scripts/ci/run_unit_tests.sh x86_64        (TIMEOUT=960, VSOCK=n NET=n, make QEMU defaults)
# No PARALLEL / CPUS / MEM / taskset knobs: parameters are the CI defaults. It just
# repeats the normal run until the intermittent hang shows up on its own.
# Derived from plan/hunt_ci_baseline.sh.
#
# The target tree must carry plan/reefs_ci_diagnostic.patch (XKPROBE timestamps +
# KFEAT_SNAPSHOT=y in the x86 defconfig) so a stuck run prints symbolizable stacks.
#
# Usage:
#   plan/hunt_reefs_hang.sh [hours]
#   MAX_ITERS=50 plan/hunt_reefs_hang.sh
#   XKERNEL_DIR=$HOME/mywork/x-kernel/x-kernel2 plan/hunt_reefs_hang.sh
#
# Always runs the FULL unittest suite (exactly the CI "Unit Tests: kplat-x86_64"
# stage). The hang only reproduces in the full-suite I/O context, so there is no
# crate/module filter.
#
# Environment:
#   XKERNEL_DIR        kernel tree              (default: ~/mywork/x-kernel/x-kernel2)
#   HARNESS_ROOTFS_DIR paired harness checkout  (default: ~/mywork/starry-test-harness/starry-test-harness2)
#   ARCH               default x86_64
#   HOURS              wall-clock limit         (default 3; 0 = use MAX_ITERS only)
#   MAX_ITERS          stop after N iterations  (default 0 = unlimited)
#   MAX_CONSEC_FAIL    stop after N consecutive non-hang failures (default 5)
#   KEEP_GOING         1 = keep going after a hang instead of stopping (default 0)
#   STOP_ON_STUCK      1 = kill the run at the first UNITTEST_STUCK marker (~60s)
#                      instead of waiting for completion / the 960s timeout, so the
#                      captured snapshot + XKPROBE reflect the stuck moment (default 1)
#   STUCK_GRACE_SECS   seconds to wait after the marker before killing, so the full
#                      task snapshot finishes flushing (default 8)
#   LOG_DIR            artifacts root           (default: <x-kernel-parent>/plan/hunt-reefs-logs)
#
# On the first hang: run.log / out.log / diag.txt / stuck.txt / host.txt / meta.txt
# and kernel.debug.elf are saved under $LOG_DIR/FAIL-*. Symbolize afterwards:
#   make -C $XKERNEL_DIR symbolize LOG=$LOG_DIR/FAIL-*/run.log
set -uo pipefail

# CI has no tty; a tty makes GNU timeout put QEMU in a background process group,
# where -nographic stops on SIGTTOU/SIGTTIN.
exec </dev/null

XKERNEL_DIR="${XKERNEL_DIR:-$HOME/mywork/x-kernel/x-kernel2}"
XKERNEL_DIR=$(cd "$XKERNEL_DIR" 2>/dev/null && pwd) || { echo "error: bad XKERNEL_DIR" >&2; exit 2; }
HARNESS_ROOTFS_DIR="${HARNESS_ROOTFS_DIR:-$HOME/mywork/starry-test-harness/starry-test-harness2}"
ARCH="${ARCH:-x86_64}"
HOURS="${1:-${HOURS:-3}}"
MAX_ITERS="${MAX_ITERS:-0}"
MAX_CONSEC_FAIL="${MAX_CONSEC_FAIL:-5}"
KEEP_GOING="${KEEP_GOING:-0}"
STOP_ON_STUCK="${STOP_ON_STUCK:-1}"
STUCK_GRACE_SECS="${STUCK_GRACE_SECS:-8}"
NAME=$(basename "$XKERNEL_DIR")
LOG_DIR="${LOG_DIR:-$(dirname "$XKERNEL_DIR")/plan/hunt-reefs-logs}"
TARGET_DIR="${TARGET_DIR:-$LOG_DIR/target/$NAME-$ARCH}"
ROOTFS_CACHE_DIR="${ROOTFS_CACHE_DIR:-$LOG_DIR/rootfs}"

STUCK_SIG="UNITTEST_STUCK"
TEE_TEST="tee_kernel::tee::tee_ree_fs::tests_tee_ree_fs::test_ree_fs_primitive_operations"
info() { echo "[hunt $(date +%H:%M:%S)] $*" >&2; }
die() { echo "[hunt] error: $*" >&2; exit 2; }

case "$HOURS$MAX_ITERS$MAX_CONSEC_FAIL$STUCK_GRACE_SECS" in *[!0-9]*) die "HOURS/MAX_ITERS/MAX_CONSEC_FAIL/STUCK_GRACE_SECS must be integers" ;; esac

cd "$XKERNEL_DIR" || die "cd failed"
[ -x scripts/ci/run_unit_tests.sh ] || die "not an x-kernel tree: $XKERNEL_DIR"
[ -f "platforms/kplat-$ARCH/qemu_defconfig" ] || die "missing defconfig for $ARCH"
for tool in flock make timeout stdbuf tee sed grep pgrep "qemu-system-$ARCH"; do
    command -v "$tool" >/dev/null 2>&1 || die "missing tool: $tool"
done

# Diagnostic patch must be present: XKPROBE timestamps + snapshot backtraces.
grep -q 'XKPROBE' fs/filesystems/kext4/src/writeback_io.rs 2>/dev/null ||
    die "tree lacks reefs_ci_diagnostic.patch (no XKPROBE); apply it first"
grep -qx 'KFEAT_SNAPSHOT=y' "platforms/kplat-$ARCH/qemu_defconfig" ||
    die "defconfig lacks KFEAT_SNAPSHOT=y; stuck runs would print no backtraces"

mkdir -p "$LOG_DIR" "$ROOTFS_CACHE_DIR" "$TARGET_DIR" || die "cannot create work dirs"
exec 9>"$LOG_DIR/$NAME.lock"
flock -n 9 || die "another instance is already running on this tree: $XKERNEL_DIR"

REV=$(git rev-parse --short HEAD 2>/dev/null || echo unknown)
info "start: tree=$XKERNEL_DIR rev=$REV scope=full-suite arch=$ARCH hours=$HOURS max_iters=$MAX_ITERS"
info "paths: target=$TARGET_DIR logs=$LOG_DIR rootfs=$ROOTFS_CACHE_DIR"

# Activate the snapshot-enabled defconfig (CI script reads .config).
cp -f "platforms/kplat-$ARCH/qemu_defconfig" .config || die "defconfig copy failed"
scripts/ci/prepare_unittest_config.sh .config || die "prepare_unittest_config failed"
make defconfig >/dev/null || die "make defconfig failed"
grep -qx 'KFEAT_SNAPSHOT=y' .config || die "KFEAT_SNAPSHOT not active in .config"

if [ ! -f "$TARGET_DIR/xkmake/kplat-$ARCH/release/kernel.bzimg" ]; then
    blog="$LOG_DIR/build-$(date +%Y%m%d-%H%M%S).log"
    info "building full unittest kernel (log: $blog)"
    XKERNEL_ENABLE_COVERAGE=0 TARGET_DIR="$TARGET_DIR" \
        make UNITTEST=y VSOCK=n NET=n build >"$blog" 2>&1 ||
        { tail -40 "$blog" >&2; die "build failed"; }
fi
export TARGET_DIR XKERNEL_ENABLE_COVERAGE=0 HARNESS_ROOTFS_DIR
unset UNITTEST_CRATE

# Warm the rootfs cache once (CI script reuses it via ROOTFS_CACHE_DIR).
ROOTFS_CACHE_DIR="$ROOTFS_CACHE_DIR" scripts/ci/prepare_rootfs_cache.sh "$ARCH" \
    >"$LOG_DIR/rootfs.log" 2>&1 ||
    { tail -20 "$LOG_DIR/rootfs.log" >&2; die "rootfs cache unavailable"; }

if [ -f disk.img ]; then
    [ -f "$LOG_DIR/disk.img.bak" ] || cp -f disk.img "$LOG_DIR/disk.img.bak"
fi

deadline=$(( $(date +%s) + HOURS * 3600 ))
iters=0; passes=0; other=0; consec_fail=0
RUN_PID=
trap '[ -n "$RUN_PID" ] && kill_tree "$RUN_PID" TERM 2>/dev/null; echo "[hunt] interrupted: iters=$iters" >&2; exit 130' INT TERM

host_snapshot() {
    local out=$1
    {
        date +%T
        uptime
        echo "qemu_instances: $(pgrep -c "qemu-system-$ARCH" 2>/dev/null || echo 0)"
        for f in /sys/fs/cgroup/cpu.stat /sys/fs/cgroup/cpu/cpu.stat; do
            if [ -r "$f" ]; then tr '\n' ' ' <"$f"; echo; break; fi
        done
    } >"$out" 2>/dev/null
}

save_failure() {
    local ts=$1 kind=$2
    local dir="$LOG_DIR/FAIL-$ts-$kind"
    mkdir -p "$dir"
    cp -f "$LOG_DIR/run-$ts.log" "$dir/run.log" 2>/dev/null || true
    cp -f "$LOG_DIR/out-$ts.log" "$dir/out.log" 2>/dev/null || true
    host_snapshot "$dir/host.txt"
    {
        echo "kind: $kind"
        echo "iter: $iters"
        echo "kernel: $REV"
        echo "scope: full-suite"
        echo "debug_elf: $dir/kernel.debug.elf"
        echo "symbolize: make -C $XKERNEL_DIR symbolize LOG=$dir/run.log"
    } >"$dir/meta.txt"
    grep -nE 'XKPROBE|UNITTEST_STUCK|panicked|RESULT .*FAILED|FAILED_TESTS|Test results|timed out' \
        "$dir/out.log" >"$dir/diag.txt" 2>/dev/null || true
    grep -n 'UNITTEST_STUCK' "$dir/out.log" >"$dir/stuck.txt" 2>/dev/null || true
    local elf="$TARGET_DIR/xkmake/kplat-$ARCH/release/kernel.debug.elf"
    [ -f "$elf" ] && cp --reflink=auto -f "$elf" "$dir/kernel.debug.elf" 2>/dev/null || true
    echo "$dir"
}

# Kill a process and all its descendants (children first), by PID. Used instead of
# a process-group kill: the run shares this script's PGID on the CI agent, so
# `kill -- -PGID` would also take down the hunt script and sibling VMs.
descendants() {
    local p=$1 c
    for c in $(pgrep -P "$p" 2>/dev/null); do
        descendants "$c"
        echo "$c"
    done
}
kill_tree() {
    local root=$1 sig=${2:-TERM} p
    for p in $(descendants "$root"); do
        kill -"$sig" "$p" 2>/dev/null || true
    done
    kill -"$sig" "$root" 2>/dev/null || true
}

while :; do
    [ "$HOURS" -gt 0 ] && [ "$(date +%s)" -ge "$deadline" ] && break
    iters=$((iters + 1))
    ts=$(date +%Y%m%d-%H%M%S)
    host_snapshot "$LOG_DIR/host-$ts.txt"

    # Run in the background; STOP_ON_STUCK kills its process tree at the first
    # stuck marker instead of waiting for completion / the 960s wrapper timeout.
    ROOTFS_CACHE_DIR="$ROOTFS_CACHE_DIR" SKIP_KERNEL_BUILD=1 TARGET_DIR="$TARGET_DIR" \
        scripts/ci/run_unit_tests.sh "$ARCH" >"$LOG_DIR/run-$ts.log" 2>&1 &
    run_pid=$!
    RUN_PID=$run_pid

    # Watcher: stop the run at the first UNITTEST_STUCK (~60s). Grace lets the full
    # task snapshot flush before the kill, so the saved stack/XKPROBE show the stuck
    # moment. The main shell reaps the run with `wait` (no zombie liveness guessing).
    watcher_pid=
    if [ "$STOP_ON_STUCK" = 1 ]; then
        (
            while kill -0 "$run_pid" 2>/dev/null; do
                if grep -q "$STUCK_SIG" unittest-output.log 2>/dev/null; then
                    info "UNITTEST_STUCK iter=$iters; grace ${STUCK_GRACE_SECS}s for snapshot, then stop"
                    sleep "$STUCK_GRACE_SECS"
                    kill_tree "$run_pid" TERM
                    sleep 1
                    kill_tree "$run_pid" KILL
                    break
                fi
                sleep 1
            done
        ) &
        watcher_pid=$!
    fi
    wait "$run_pid"; rc=$?
    RUN_PID=
    if [ -n "$watcher_pid" ]; then
        kill_tree "$watcher_pid" TERM
        wait "$watcher_pid" 2>/dev/null || true
    fi
    cp -f unittest-output.log "$LOG_DIR/out-$ts.log" 2>/dev/null || true

    if grep -q "$STUCK_SIG" "$LOG_DIR/out-$ts.log" 2>/dev/null; then
        dir=$(save_failure "$ts" HANG)
        info "CAPTURED HANG: iter=$iters rc=$rc dir=$dir"
        info "stuck: $(grep -m1 'UNITTEST_STUCK' "$dir/stuck.txt" 2>/dev/null)"
        info "symbolize: make -C $XKERNEL_DIR symbolize LOG=$dir/run.log"
        echo "=================================================================="
        tail -40 "$dir/diag.txt" 2>/dev/null
        echo "=================================================================="
        [ "$KEEP_GOING" = 1 ] || exit 0
    elif grep -q 'UNITTEST_STATUS: ALL_TESTS_PASSED' "$LOG_DIR/out-$ts.log" 2>/dev/null; then
        # Marker-based: coverage tooling may fail locally (rc!=0) after tests pass.
        passes=$((passes + 1)); consec_fail=0
        info "iter=$iters PASS (rc=$rc)"
    else
        other=$((other + 1)); consec_fail=$((consec_fail + 1))
        dir=$(save_failure "$ts" OTHERFAIL)
        info "iter=$iters rc=$rc OTHERFAIL($other) dir=$dir"
        tail -n 12 "$LOG_DIR/run-$ts.log" 2>/dev/null >&2
        if [ "$MAX_CONSEC_FAIL" -gt 0 ] && [ "$consec_fail" -ge "$MAX_CONSEC_FAIL" ]; then
            die "$consec_fail consecutive failures, environment looks broken (see $dir)"
        fi
    fi

    ls -1t "$LOG_DIR"/run-*.log 2>/dev/null | tail -n +41 | xargs -r rm -f
    ls -1t "$LOG_DIR"/out-*.log 2>/dev/null | tail -n +41 | xargs -r rm -f
    ls -1t "$LOG_DIR"/host-*.txt 2>/dev/null | tail -n +41 | xargs -r rm -f
    if [ "$MAX_ITERS" -gt 0 ] && [ "$iters" -ge "$MAX_ITERS" ]; then
        info "MAX_ITERS=$MAX_ITERS reached"; break
    fi
done

info "done: iters=$iters passes=$passes otherfail=$other rev=$REV"
[ "$passes" -gt 0 ] && exit 0
exit 1