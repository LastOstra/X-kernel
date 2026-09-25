#!/usr/bin/env bash
# run-rsext4.sh —— 运行 rsext4 基准，产出 CSV 结果行。
#
# rsext4 的基准入口是 src/bin/bench.rs，cargo 自动发现为名为 "bench" 的可执行目标，
# 所以用 --bin bench 指定它（而不是默认的 src/main.rs）。
#
# rsext4 在内存里现场 mkfs + mount（RamBlockDev），不需要外部镜像，
# 因此本脚本不依赖 prepare-image.sh。
#
# 输出约定（与 bench.rs 一致）：
#   stdout 只打印 7 字段 CSV 数据行（无表头）：
#     implementation,workload,block_size_bytes,size_bytes,round,elapsed_s,throughput_mib_s
#   stderr 打印进度信息。
# 本脚本把 stdout 追加进 results/rsext4.csv，stderr 原样显示在终端。
set -euo pipefail
source "$(dirname "$0")/bench.conf"

mkdir -p "$RESULTS_DIR" "$RUN_DIR"
OUT="$RESULTS_DIR/rsext4.csv"
: > "$OUT"   # 清空旧结果

for bs in "${BLOCK_SIZES[@]}"; do
    echo "[rsext4] block-size=$bs 开始..." >&2
    # 子 shell 里 cd 到树外目录，避免读到 x-kernel 根的 .cargo/config.toml（见 bench.conf 说明）。
    (
        cd "$RUN_DIR"
        cargo "$HOST_TOOLCHAIN" run --release \
            --manifest-path "$RSEXT4_PROJ/Cargo.toml" --bin bench -- \
            --payload-mib "$PAYLOAD_MIB" \
            --image-mib "$RSEXT4_IMAGE_MIB" \
            --block-size "$bs" \
            --rounds "$ROUNDS"
    ) >> "$OUT"
done

echo "[rsext4] 完成，结果写入 $OUT （$(wc -l < "$OUT") 行）。" >&2
