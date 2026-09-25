#!/usr/bin/env bash
# run-fio-serial.sh —— 「串行版 / 单作业版」写侧对照实验的注入与取回。
#
# 这是 run-fio-guest.sh 的姊妹脚本，只负责本轮新增的两个 job 文件，
# 不改动也不重跑原有的 write / prepare / read / nofsync / blkdev 作业，
# 尤其不会覆盖 out-write.json（那是并发版的原始证据）。
#
# 子命令：
#   inject   把 kext4-wserial.fio / kext4-wsolo.fio / kext4-nfserial.fio 写进 disk.img
#   clean    删掉本轮的 out-*.json 和 ws*/solo4k/nfs* 测试文件（重跑前用）
#   collect  取回 JSON，出吞吐 CSV，并打印 write/sync 延迟对照表
#
# 前提：guest 里的 /root/fiotest/fio 二进制由 run-fio-guest.sh inject 注入，
# 本脚本不重复注入（也避免再动那份 6.6 MiB 的静态二进制）。
#
# 和 run-fio-guest.sh 一样用 debugfs 而不是 mount：沙箱屏蔽了 /dev，
# loop 挂载不可用；debugfs 直接改 ext4 元数据，不需要提权。
# 操作镜像前必须确认 QEMU 已退出，否则两边同时写会损坏文件系统。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../../../.." && pwd)"
IMG="${IMG:-$REPO/disk.img}"
RESULTS="$HERE/../results"
GUEST_DIR="/root/fiotest"

# 本轮新增的 job 文件（宿主名与 guest 内名一致）。
# nfserial 是补测「串行 + 完全不落盘」口径：每节 stonewall、fsync=0，
# 作业名带 -nf 后缀，与 wserial 的 seqwrite-* 不撞名，可以进同一张
# guest-fio-serial.csv。
JOBS=(kext4-wserial.fio kext4-wsolo.fio kext4-nfserial.fio)
# guest 侧产生的输出，collect / clean 以这份列表为准。
PHASES=(wserial wsolo nfserial)
# 三个 job 文件里用到的 filename；unlink=1 正常会自己删掉，clean 是兜底。
TEST_FILES=(ws4k ws16k ws64k ws128k wsrw4k solo4k
            nfs4k nfs16k nfs64k nfs128k nfsrw4k)

need() {
    command -v "$1" >/dev/null 2>&1 || { echo "[serial] 缺少工具：$1" >&2; exit 1; }
}

dbw() { # 以读写方式执行一组 debugfs 命令
    local cf; cf="$(mktemp)"
    printf '%s\n' "$1" > "$cf"
    debugfs -w -f "$cf" "$IMG"
    local rc=$?
    rm -f "$cf"
    return $rc
}

check_img() {
    need debugfs
    [ -b "$IMG" ] && { echo "[serial] $IMG 是块设备，拒绝操作" >&2; exit 1; }
    [ -f "$IMG" ] || { echo "[serial] 找不到镜像 $IMG" >&2; exit 1; }
    if pgrep -a qemu >/dev/null 2>&1; then
        echo "[serial] 警告：检测到 qemu 进程仍在运行，请先退出 guest 再操作镜像" >&2
        exit 1
    fi
}

do_inject() {
    check_img

    # 只在没有备份时创建；已存在的 disk.img.bak-fio 是最初那份，绝不覆盖。
    if [ ! -f "$IMG.bak-fio" ]; then
        cp --sparse=always "$IMG" "$IMG.bak-fio"
        echo "[serial] 已备份 -> $IMG.bak-fio" >&2
    else
        echo "[serial] 备份已存在，跳过：$IMG.bak-fio" >&2
    fi

    # guest 里必须已经有 fio 二进制，否则作业跑不起来。
    if ! debugfs -R "stat $GUEST_DIR/fio" "$IMG" >/dev/null 2>&1; then
        echo "[serial] guest 里没有 $GUEST_DIR/fio，请先执行：" >&2
        echo "         $HERE/run-fio-guest.sh inject" >&2
        exit 1
    fi

    local cmds=""
    for j in "${JOBS[@]}"; do
        [ -f "$HERE/$j" ] || { echo "[serial] 缺少 $HERE/$j" >&2; exit 1; }
        # debugfs 的 rm 不接受 -f；目标不存在时的报错无害，会继续执行后面的 write。
        cmds+="
rm $GUEST_DIR/$j
write $HERE/$j $GUEST_DIR/$j"
    done
    dbw "$cmds" >/dev/null

    echo "[serial] 注入完成：" >&2
    debugfs -R "ls -l $GUEST_DIR" "$IMG" 2>/dev/null | grep -E 'wserial|wsolo|nfserial' >&2 || true
    cat >&2 <<EOF

下一步（必须在真实终端里做，沙箱看不到 /dev/kvm）：
  cd $REPO
  cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig
  make run ACCEL=y
  # 启动完在串口 shell 里依次输入（三条命令，约一分钟内跑完）：
  cd /root/fiotest
  ./fio --output-format=json --output=out-wsolo.json kext4-wsolo.fio
  ./fio --output-format=json --output=out-wserial.json kext4-wserial.fio
  ./fio --output-format=json --output=out-nfserial.json kext4-nfserial.fio
  exit            # init 退出会 sync 并断电，JSON 才能安全落盘
  # 然后回到宿主执行：$0 collect
EOF
}

do_clean() {
    check_img
    local cmds=""
    for j in "${PHASES[@]}"; do
        cmds+="
rm $GUEST_DIR/out-$j.json"
    done
    for f in "${TEST_FILES[@]}"; do
        cmds+="
rm $GUEST_DIR/$f"
    done
    dbw "$cmds" >/dev/null
    echo "[serial] 已清理本轮的输出和测试文件" >&2
}

do_collect() {
    check_img
    mkdir -p "$RESULTS"
    local got=0
    for j in "${PHASES[@]}"; do
        if debugfs -R "dump $GUEST_DIR/out-$j.json $RESULTS/guest-$j.json" "$IMG" 2>/dev/null \
           && [ -s "$RESULTS/guest-$j.json" ]; then
            echo "[serial] 取回 out-$j.json ($(stat -c %s "$RESULTS/guest-$j.json") 字节)" >&2
            got=$((got + 1))
        else
            rm -f "$RESULTS/guest-$j.json"
            echo "[serial] 没有 out-$j.json（这一步还没在 guest 里跑过？）" >&2
        fi
    done
    [ "$got" -gt 0 ] || { echo "[serial] 没有任何结果可解析" >&2; exit 1; }

    # 显式列出文件名而不是用 guest-w*.json：那个通配会把并发版的
    # guest-write.json 一起吞进来，导致 CSV 里同名作业出现两行无法区分。
    local csvs=()
    for j in "${PHASES[@]}"; do
        [ -s "$RESULTS/guest-$j.json" ] && csvs+=("$RESULTS/guest-$j.json")
    done
    python3 "$HERE/parse-fio.py" xkernel-kext4 "${csvs[@]}" \
        > "$RESULTS/guest-fio-serial.csv"
    echo "[serial] 吞吐 -> $RESULTS/guest-fio-serial.csv" >&2

    # 延迟对照表：并发版（已有证据）vs 串行版 vs 单作业版。
    # 关键看 W max（最慢的一次 write）和 S p50（fsync 中位数）如何变化。
    python3 - "$RESULTS" <<'PY'
import json, os, sys
results = sys.argv[1]
sources = [
    ("并发 5 作业", "guest-write.json"),
    ("串行 5 作业", "guest-wserial.json"),
    ("单作业基线",  "guest-wsolo.json"),
    ("并发无fsync", "guest-nofsync.json"),
]
def ms(v):
    return "-" if not v else f"{v / 1e6:.3f}ms"
print(f"{'来源':<12} {'作业':<18} {'W p50':>10} {'W max':>11} "
      f"{'S p50':>11} {'S max':>11} {'S 次数':>7}")
print("-" * 88)
for label, name in sources:
    path = os.path.join(results, name)
    if not os.path.exists(path):
        print(f"{label:<12} （缺 {name}，尚未取回）")
        continue
    doc = json.load(open(path, encoding="utf-8"))
    for job in doc["jobs"]:
        w = job["write"].get("clat_ns", {})
        # fio 3.36 的 sync 统计只有 lat_ns，没有 total_lat_ns（write 侧才是 clat_ns）。
        sync = job.get("sync") or {}
        s = sync.get("lat_ns") or sync.get("total_lat_ns") or {}
        wp = (w.get("percentile") or {}).get("50.000000", 0)
        sp = (s.get("percentile") or {}).get("50.000000", 0)
        print(f"{label:<12} {job['jobname']:<18} {ms(wp):>10} {ms(w.get('max')):>11} "
              f"{ms(sp):>11} {ms(s.get('max')):>11} "
              f"{(job.get('sync') or {}).get('total_ios', 0):>7}")
    print()
PY
}

case "${1:-}" in
    inject)  do_inject ;;
    clean)   do_clean ;;
    collect) do_collect ;;
    *) echo "用法: $0 {inject|clean|collect}" >&2; exit 2 ;;
esac
