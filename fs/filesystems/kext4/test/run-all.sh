#!/usr/bin/env bash
# run-all.sh —— 一键跑完三方基准，并把结果合并成一张带表头的总表。
#
# 用法：
#   bash run-all.sh            # 跑全部三方
# 也可单独跑某一方：
#   bash run-rsext4.sh
#   bash run-ext4-rs.sh
#   bash run-kext4.sh
#
# 产物（都在 results/ 下）：
#   rsext4.csv   ext4_rs.csv   kext4.csv   —— 各方原始 CSV 行（无表头）
#   kext4.log    —— kext4 的完整 QEMU 控制台输出（排障用）
#   all.csv      —— 合并后的总表（带表头），方便直接看/导入表格软件
#
# ── 看结果前必须知道的比较口径（重要）──────────────────────────────────
# 三方“被计时的工作量”相同（都是 2 MiB 文件、4 KiB 文件系统块、
# 同样的块大小档位与轮数），但承载它的容器大小按各自 mkfs/fixture 下限取，
# 不强制统一：rsext4 32 MiB（其 mkfs 元数据开销大，实测最小可用容器）、
# ext4_rs 8 MiB、kext4 内核合成设备约 8 MiB。rsext4 实测吞吐与容器大小无关，
# 所以容器不同不影响公平。但运行环境不同，绝对数值不能直接画等号：
#   - rsext4 / ext4_rs 跑在宿主真实 CPU 上（用户态程序）。
#   - kext4 跑在 QEMU 虚拟机里。run-kext4.sh 用 ACCEL=y 请求 KVM 硬件加速；
#     若宿主 /dev/kvm 对当前 shell 不可见，xkmake 会静默退回 TCG 纯软件模拟，
#     时间被成倍放大。实际生效的是哪个，看 run-kext4.sh 输出的“加速器：”一行。
#     无论 KVM 还是 TCG，它走的都是组件级路径、冷缓存用清缓存+重载 inode 替代、
#     测试日志无 revoke 且每次提交同步 checkpoint（偏保守）。
#   - 日志轴：宿主两方都无日志（rsext4 显式关、ext4_rs 未实现）；kext4 的
#     “创建+扩展”写路径强制要日志，关不掉。所以 kext4 报两组写：
#     write（带日志）与 overwrite（预分配后 DataOnly 覆盖，走无日志分支）。
#     与宿主写负载可比的是 overwrite；write - overwrite 就是日志带来的开销。
# 因此 kext4 的数字应单独看趋势（块大小变大时吞吐如何变化），
# 与宿主两方比的是“形状/相对关系”，不是“谁快多少倍”的绝对值。
# 这些差异在 src/bench.rs 模块文档里也有记录。
#
# ── ext4_rs 数据口径披露 ────────────────────────────────────────────────
# ext4_rs 原版有一个 bug：get_last_extent() 在 extent 树 depth=0（根内联在
# inode 里）时，错误地把内联根当成磁盘块去 load，导致对同一文件第二次
# write_at 就崩溃（其自带 main.rs 只做一次超大 write_at，从未触发此路径）。
# 为拿到与 rsext4/kext4 同口径的“分块连续写”数据，这里对该函数打了一处
# 最小修复（depth=0 时直接读内联根，照搬同项目已正确的 find_extent 写法）。
# 因此下方 ext4_rs 数字是“修复后”的结果，非原始 vendored 代码。
# 修改位置：fs/filesystems/linux/ext4_rs/src/ext4_impls/inode.rs
set -euo pipefail
source "$(dirname "$0")/bench.conf"

mkdir -p "$RESULTS_DIR"

# 1) 先准备 ext4_rs 需要的镜像（rsext4/kext4 不需要）。
"$BENCH_DIR/prepare-image.sh"

# 2) 依次跑三方。每方内部已按块大小档位循环。
"$BENCH_DIR/run-rsext4.sh"
"$BENCH_DIR/run-ext4-rs.sh"
"$BENCH_DIR/run-kext4.sh"

# 3) 合并成总表（带表头）。三方原始文件都是无表头的 7 字段 CSV。
ALL="$RESULTS_DIR/all.csv"
echo "implementation,workload,block_size_bytes,size_bytes,round,elapsed_s,throughput_mib_s" > "$ALL"
cat "$RESULTS_DIR/rsext4.csv" "$RESULTS_DIR/ext4_rs.csv" "$RESULTS_DIR/kext4.csv" >> "$ALL"

data_rows=$(( $(wc -l < "$ALL") - 1 ))
echo "[all] 合并完成 -> $ALL （共 $data_rows 行数据）。" >&2
echo "[all] 提示：kext4 行在 QEMU 里测得（实际加速器见 run-kext4.sh 的“加速器：”输出），" >&2
echo "[all]       与宿主两方只可比趋势，不可比绝对值。" >&2
