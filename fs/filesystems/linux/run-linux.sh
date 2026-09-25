#!/usr/bin/env bash
# run-linux.sh —— 用跑 X-Kernel 的同一套 QEMU/KVM 参数，启动这份下载来的 Linux 内核。
#
# 目的：给 KExt4 提供一个「同一台虚拟机、同一份 rootfs、同一块 virtio-blk 盘」
# 的真 Linux 对照环境。与 xtask/xkmake/src/qemu.rs 里 kplat-aarch64 的参数逐项对齐：
#   X-Kernel: -cpu host -accel kvm -machine virt,gic-version=3 -m 1g -smp 4
#             -device virtio-blk-pci,drive=disk0
#             -drive id=disk0,if=none,format=raw,file=disk.img -nographic
# 唯一的差别是 Linux 需要 -append 指定 root= 和 console=（X-Kernel 不用）。
#
# 用法：
#   ./run-linux.sh            # KVM（宿主真实终端里跑；沙箱内没有 /dev/kvm）
#   ./run-linux.sh --tcg      # 无 KVM 时用 TCG 纯软件模拟，慢但能启动
#   ./run-linux.sh --shell    # init=/bin/sh，只验证「内核 + virtio-blk + ext4」通不通，
#                             #   不跑 OpenRC，排除 rootfs 服务脚本的干扰
#   PERSIST=1 ./run-linux.sh  # 直接写 disk.img（默认 snapshot=on，改动落到临时文件）
#
# 关机：guest 里执行 poweroff -f；想强退 QEMU 用串口转义 Ctrl-a x。
# 别在 PID 1 的 shell 里敲 exit——init 一死内核必 panic（已配好 panic 后自动退出）。
#
# 默认 snapshot=on：disk.img 是 KExt4 那轮 fio 的现场，里面有 out-*.json 证据，
# 真 Linux 挂上去会重放日志、写脏数据，所以默认只读式快照启动。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="$HERE/linux"
BUILD="${BUILD:-$HERE/build-arm64}"
IMAGE="$BUILD/arch/arm64/boot/Image"
REPO="$(cd "$HERE/../../.." && pwd)"
DISK_IMG="${DISK_IMG:-$REPO/disk.img}"
QEMU="${QEMU:-qemu-system-aarch64}"

MEM="${MEM:-1g}"
SMP="${SMP:-4}"          # 对齐 X-Kernel .config 的 NR_CPUS=4
HOSTFWD_PORT="${HOSTFWD_PORT:-61005}"

ACCEL=(-cpu host -accel kvm -machine virt,gic-version=3)
USE_KVM=1
# 允许调用方（run-fio-linux.sh）预置追加参数，比如 init=<脚本> phase=<阶段>；
# 带 '=' 的未知 cmdline 参数会被内核当环境变量传给 init，脚本据此选阶段。
EXTRA_APPEND="${EXTRA_APPEND:-}"
for arg in "$@"; do
    case "$arg" in
        --tcg)
            # 没有 /dev/kvm 时的退路：TCG 全软件模拟，启动要几分钟。
            ACCEL=(-cpu cortex-a76 -machine virt,gic-version=3 -accel tcg)
            USE_KVM=0
            echo "[linux] 注意：TCG 模拟，比 KVM 慢一到两个数量级" >&2
            ;;
        --shell) EXTRA_APPEND="$EXTRA_APPEND init=/bin/sh" ;;
        *) echo "[linux] 未知参数：$arg" >&2; exit 2 ;;
    esac
done

# KVM 需要 /dev/kvm；AI 沙箱里看不到它，只能走 --tcg。
if [ "$USE_KVM" = 1 ] && [ ! -e /dev/kvm ]; then
    echo "[linux] 本机没有 /dev/kvm（沙箱环境）。请在宿主真实终端里跑，" >&2
    echo "        或退而求其次用 --tcg（慢一到两个数量级）。" >&2
    exit 1
fi

[ -f "$IMAGE" ] || {
    echo "[linux] 找不到内核镜像 $IMAGE，先编译：" >&2
    echo "        cd $SRC && make O=$BUILD ARCH=arm64 defconfig" >&2
    echo "        make O=$BUILD ARCH=arm64 -j\$(nproc) Image" >&2
    exit 1
}
[ -f "$DISK_IMG" ] || { echo "[linux] 找不到 rootfs 镜像 $DISK_IMG" >&2; exit 1; }
command -v "$QEMU" >/dev/null || { echo "[linux] 找不到 $QEMU" >&2; exit 1; }

# 快照模式下 QEMU 把写入落到自己的临时文件，disk.img 一个字节都不会变。
if [ "${PERSIST:-0}" = "1" ]; then
    DRIVE="id=disk0,if=none,format=raw,file=$DISK_IMG"
    echo "[linux] PERSIST=1：直接读写 $DISK_IMG（会改动原始镜像）" >&2
else
    DRIVE="id=disk0,if=none,format=raw,file=$DISK_IMG,snapshot=on"
fi

# console=ttyAMA0 是 qemu virt 的 PL011（X-Kernel 侧也是 PL011：
# KFEAT_DRIVER_CONSOLE_PL011=y，BOOT_CONSOLE_ADDR=0x9000000），
# earlycon 让解压/初始化阶段的输出也能看到，不然黑屏到 tty 注册为止。
# panic=-1：panic 后立刻请求复位，配合下面的 -no-reboot 让 QEMU 直接退出，
# 否则默认 panic_timeout=0，内核打完栈就死等，看起来像"卡住"。
# 注意 /sbin/init 最后是 exec /bin/bash -l，bash 就是 PID 1，
# 在里面敲 exit 必然触发 "Attempted to kill init" panic；关机要用 poweroff -f。
APPEND="root=/dev/vda rw rootwait console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1$EXTRA_APPEND"

echo "[linux] 内核    = $IMAGE" >&2
echo "[linux] rootfs  = $DISK_IMG ($(stat -c %s "$DISK_IMG") 字节)" >&2
echo "[linux] cmdline = $APPEND" >&2

exec "$QEMU" \
    -m "$MEM" -smp "$SMP" \
    -no-reboot \
    "${ACCEL[@]}" \
    -kernel "$IMAGE" \
    -append "$APPEND" \
    -device virtio-blk-pci,drive=disk0 \
    -drive "$DRIVE" \
    -device virtio-net-pci,netdev=net0 \
    -netdev "user,id=net0,hostfwd=tcp::${HOSTFWD_PORT}-:5555" \
    -nographic
