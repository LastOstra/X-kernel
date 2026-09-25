#!/usr/bin/env bash
# run-kext4.sh —— 在 QEMU 里运行 kext4 的内核基准（unittest），抓取 CSV 结果行。
#
# 与宿主两方的根本区别（结果必须单列、不可直接同表比较绝对值）：
#   1. 运行环境：rsext4/ext4_rs 是宿主用户态程序，跑在宿主真实 CPU 上；
#      kext4 跑在 QEMU 虚拟机里。本脚本用 ACCEL=y 开启硬件加速（KVM），让 guest
#      代码直接跑在宿主真实 CPU 上，消掉 TCG 纯软件逐条翻译带来的 CPU 模拟倍数。
#      注意：即便如此，kext4 的绝对数值仍不能和宿主两方直接画等号——kext4 的
#      write 组每个 chunk 都要同步做一次“有序写回 + 日志提交 + checkpoint”，
#      这部分工作量 KVM 消不掉；overwrite 组才是与宿主两方（无日志）负载可比的
#      那一组。
#   2. 代码路径：kext4 走组件级路径（手工合成超级块/位图 + 直接对 inode 读写），
#      跳过 mount/根 inode/namei；宿主两方走 mkfs+mount+open 的完整路径。
#   3. 冷缓存：kext4 读测试无法重新挂载，改用“清空元数据块缓存 + 重载 inode”
#      来模拟冷缓存；宿主两方用 remount/reopen。
#   4. 日志：宿主两方都没开日志（rsext4 显式关，ext4_rs 根本没实现），而 kext4
#      的“创建+扩展”写路径强制要求日志，关不掉。所以 kext4 用两组写来隔离日志
#      开销：write（带日志）与 overwrite（预分配后覆盖，走无日志分支）。
#      另外 kext4 安装的测试日志没有 revoke 特性，每次提交都同步 checkpoint，
#      这是偏保守（对 kext4 不利）的方向。
#   以上差异都已在 src/bench.rs 的模块文档里注明。
#
# 运行机制：
#   make UNITTEST=y 把 kext4::bench 的测试编进内核 unittest 入口，在 QEMU 里跑。
#   测试全部跑完后，内核在 entry/src/main.rs 里调用 power_off() 关掉 QEMU，
#   所以 make 会自己返回，脚本不会挂起。
#   基准的 CSV 行通过 ktest_println! 打到串口控制台，混在内核启动输出里，
#   本脚本把整个控制台存成 kext4.log，再用 grep 精确抽出 7 字段 CSV 行。
set -euo pipefail
source "$(dirname "$0")/bench.conf"

mkdir -p "$RESULTS_DIR"
LOG="$RESULTS_DIR/kext4.log"
OUT="$RESULTS_DIR/kext4.csv"

echo "[kext4] 构建并运行 unittest（UNITTEST_CRATE=kext4::bench, ACCEL=y 请求 KVM）..." >&2
echo "[kext4] 控制台输出实时写入 $LOG ..." >&2

# 临时关闭 set -e：即使个别测试失败（make 可能返回非零），
# 也要先把控制台抓全、把能抽的 CSV 抽出来，再报告状态。
set +e
(
    cd "$REPO_ROOT"
    # ACCEL=y：开启硬件加速（KVM），guest 直接跑在宿主 CPU 上；
    #           不再用 ACCEL=n 的 TCG 纯软件逐条翻译。
    #           注意 xkmake 会探测 /dev/kvm，探测不到时静默退回 TCG，
    #           所以要确认 QEMU 命令行里真的出现了 `-accel kvm`。
    # VSOCK=n：bench 不用 vsock，而 vhost-vsock 需要宿主 /dev/vhost-vsock；
    #           在受限 shell 里该节点不可见，会导致 QEMU 直接启动失败。
    make UNITTEST=y UNITTEST_CRATE=kext4::bench ACCEL=y VSOCK=n run
) > "$LOG" 2>&1
make_rc=$?
set -e

# 报告实际生效的加速器。不能只看 ACCEL=y：xkmake 探测不到 /dev/kvm 时会
# 静默退回 TCG，命令行里就不会出现 `-accel kvm`（同时 -cpu 是 cortex-a76
# 而不是 host）。这里直接从控制台日志判定，避免把 TCG 数据误当成 KVM 数据。
if grep -q -- '-accel kvm' "$LOG"; then
    echo "[kext4] 加速器：KVM（硬件加速已生效）" >&2
else
    echo "[kext4] 加速器：TCG 纯软件模拟（KVM 未生效，通常是 /dev/kvm 不可见）" >&2
fi

# 串口行可能带 \r（回车），先去掉；再精确匹配 7 字段 CSV 行。
# 字段：kext4,<write|overwrite|read>,<block_size>,<size_bytes>,<round>,<elapsed_s>,<throughput>
#   write     —— 创建并扩展文件，每个 chunk 都走“日志提交 + 同步 checkpoint”。
#   overwrite —— 先不计时地把整文件块全部分配好，再计时 DataOnly 覆盖写，
#                命中无日志的有序写回分支。write - overwrite ≈ 日志开销。
PATTERN='kext4,(write|overwrite|read),[0-9]+,[0-9]+,[0-9]+,[0-9.]+,[0-9.]+'
tr -d '\r' < "$LOG" | { grep -oE "$PATTERN" || true; } > "$OUT"

rows="$(wc -l < "$OUT")"
echo "[kext4] make 退出码=$make_rc；抽到 CSV 行数=$rows -> $OUT" >&2

if grep -q 'ALL_TESTS_PASSED' "$LOG"; then
    echo "[kext4] 测试状态：ALL_TESTS_PASSED" >&2
elif grep -q 'TESTS_FAILED' "$LOG"; then
    echo "[kext4] 警告：测试状态 TESTS_FAILED，详见 $LOG" >&2
else
    echo "[kext4] 警告：日志里没找到测试状态标记，可能未正常跑完，详见 $LOG" >&2
fi

if [ "$rows" -eq 0 ]; then
    echo "[kext4] 错误：没抽到任何 CSV 行。请检查 $LOG 末尾是否有 panic 或构建失败。" >&2
    exit 1
fi
