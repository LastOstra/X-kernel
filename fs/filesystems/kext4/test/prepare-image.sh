#!/usr/bin/env bash
# prepare-image.sh —— 为 ext4_rs 准备一个空白的 ext4 镜像（全程无需 sudo）。
#
# 为什么只有 ext4_rs 需要这一步：
#   - rsext4 自带 mkfs，在内存里现场格式化（RamBlockDev），不需要外部镜像。
#   - kext4 在内核里用手工合成的超级块/位图建文件系统，也不需要外部镜像。
#   - ext4_rs 自己不实现 mkfs，必须先用系统的 mkfs.ext4 把镜像格式化好，
#     它启动时把整个镜像读进内存当作“磁盘”。
#
# 名词解释：
#   mkfs.ext4 ：Linux 上格式化 ext4 文件系统的工具（对普通文件操作即可，无需 root）。
#   tune2fs   ：调整 ext4 参数的工具。-m 0 把“保留块比例”设为 0，
#               默认会保留 5% 空间只给 root 用，这里取消以给测试留空间。
#   dumpe2fs  ：打印 ext4 超级块信息，用来确认剩余可用块数。
set -euo pipefail
source "$(dirname "$0")/bench.conf"

mkdir -p "$RUN_DIR"

echo "[prepare] 生成 $EXT4_RS_IMAGE （${EXT4_RS_IMAGE_MIB} MiB，ext4，4 KiB 块）..."
rm -f "$EXT4_RS_IMAGE"
# 先建一个全零的稀疏文件作为“磁盘”，大小 = EXT4_RS_IMAGE_MIB MiB。
dd if=/dev/zero of="$EXT4_RS_IMAGE" bs=1M count="$EXT4_RS_IMAGE_MIB" status=none
# 格式化成 ext4，块大小 4 KiB（与 rsext4/kext4 的 4 KiB 文件系统块一致）。
mkfs.ext4 -F -b 4096 "$EXT4_RS_IMAGE" >/dev/null
# 取消 5% 保留块，给 2 MiB 写入测试留足空间。
tune2fs -m 0 "$EXT4_RS_IMAGE" >/dev/null

# 报告可用空间，确认能放下 PAYLOAD_MIB 的文件（含元数据/日志开销）。
free_blocks="$(dumpe2fs -h "$EXT4_RS_IMAGE" 2>/dev/null | awk -F: '/Free blocks/ {gsub(/ /,"",$2); print $2}')"
block_size="$(dumpe2fs -h "$EXT4_RS_IMAGE" 2>/dev/null | awk -F: '/Block size/ {gsub(/ /,"",$2); print $2}')"
if [ -n "${free_blocks:-}" ] && [ -n "${block_size:-}" ]; then
    free_mib=$(( free_blocks * block_size / 1024 / 1024 ))
    echo "[prepare] 可用空间约 ${free_mib} MiB（free_blocks=$free_blocks, block_size=$block_size）。"
    need_mib=$(( PAYLOAD_MIB + 1 ))
    if [ "$free_mib" -lt "$need_mib" ]; then
        echo "[prepare] 警告：可用空间 < ${need_mib} MiB，可能放不下 ${PAYLOAD_MIB} MiB 的测试文件。" >&2
    fi
fi
echo "[prepare] 完成。"
