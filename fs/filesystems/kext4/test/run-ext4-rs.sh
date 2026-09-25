#!/usr/bin/env bash
# run-ext4-rs.sh —— 运行 ext4_rs 基准，产出 CSV 结果行。
#
# ext4_rs 的基准入口在 Cargo.toml 里显式声明为名为 "ext4_rs_bench" 的可执行目标
# （path = src/bench_main.rs），所以用 --bin ext4_rs_bench 指定它。
#
# ext4_rs 自己不实现 mkfs，需要一个预先格式化好的空白镜像，用 --image 传入。
# 镜像不存在时本脚本自动调用 prepare-image.sh 生成。
# 基准每轮都用 std::fs::read 重新读一遍镜像（只读，不写回文件），
# 所以同一个镜像文件可被所有轮次、所有块大小复用，无需每轮复制。
#
# 输出约定与 rsext4 相同：stdout 是 7 字段 CSV 行，stderr 是进度信息。
set -euo pipefail
source "$(dirname "$0")/bench.conf"

mkdir -p "$RESULTS_DIR" "$RUN_DIR"
# 镜像缺失则先生成（幂等：已存在就跳过）。
[ -f "$EXT4_RS_IMAGE" ] || "$BENCH_DIR/prepare-image.sh"

OUT="$RESULTS_DIR/ext4_rs.csv"
: > "$OUT"

for bs in "${BLOCK_SIZES[@]}"; do
    echo "[ext4_rs] block-size=$bs 开始..." >&2
    (
        cd "$RUN_DIR"
        cargo "$HOST_TOOLCHAIN" run --release \
            --manifest-path "$EXT4_RS_PROJ/Cargo.toml" --bin ext4_rs_bench -- \
            --image "$EXT4_RS_IMAGE" \
            --payload-mib "$PAYLOAD_MIB" \
            --block-size "$bs" \
            --rounds "$ROUNDS"
    ) >> "$OUT"
done

echo "[ext4_rs] 完成，结果写入 $OUT （$(wc -l < "$OUT") 行）。" >&2
