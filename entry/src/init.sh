#!/bin/sh

export HOME=/root
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

printf "Welcome to \e[96m\e[1mKylin X\e[0m!\n"
env
echo

printf 'Use \033[1m\033[3mapt\033[0m to install packages.\n'
echo

# Do your initialization here!

# === UBSAN shift-out-of-bounds in ext4_fill_super retest (345b75652b1d24227443) START ===
# Upstream bug: fs/ext4/super.c:4190 does BLOCK_SIZE << s_log_block_size with
# s_log_block_size = 589825 -> UBSAN shift-out-of-bounds (fix c9200760da8a).
# KExt4 equivalent defense: superblock.rs decode() uses 1024u32.checked_shl(..)
# plus a 1024..=65536 range check, so the shift can never be performed.
echo "=== CVE_RETEST_START ==="

echo "--- step1: block devices ---"
ls -l /dev/vd*

echo "--- step2: check mount cmd ---"
command -v mount

echo "--- step3: mkdir /mnt ---"
mkdir -p /mnt
echo "MKDIR_RET=$?"

echo "--- step4: VARIANT_A faithful 2048B image (s_rev_level=0), no options ---"
mount -t ext4 /dev/vdb /mnt
echo "MOUNT_A_RET=$?"
ls -la /mnt

echo "--- step5: VARIANT_B diagnostic image (s_rev_level=1), no options ---"
mount -t ext4 /dev/vdc /mnt
echo "MOUNT_B_RET=$?"
ls -la /mnt

echo "--- step6: VARIANT_C faithful image + repro.c auto option errors=continue ---"
mount -t ext4 -o errors=continue /dev/vdb /mnt
echo "MOUNT_C_RET=$?"

echo "--- step7: dmesg tail (kext4 kernel messages) ---"
dmesg | tail -n 40

echo "=== CVE_RETEST_END ==="
# === UBSAN shift-out-of-bounds in ext4_fill_super retest (345b75652b1d24227443) END ===

cd ~

# Hand off to a real init only when an init system is actually installed.
# /sbin/init (e.g. openrc) assumes a full console subsystem: the reboot
# syscall, VT ioctls, and /dev/tty1-N for getty. On a minimal rootfs without
# those, execing /sbin/init just spews errors, so keep an interactive shell.
if [ -x /sbin/init ] && command -v openrc >/dev/null 2>&1; then
    exec /sbin/init
fi

# PID 1 inherited console file descriptions opened by the kernel bootstrap,
# which intentionally did not claim a controlling terminal. Reopen the console
# from user context so the session leader acquires it before starting an
# interactive fallback shell. The OpenRC path above remains free for getty.
# Keep all three descriptors readable and writable: pagers read keys from
# stderr when stdin is a pipe.
exec 0<>/dev/console 1>&0 2>&0

# Use bash if available, otherwise fall back to sh
if [ -x /bin/bash ]; then
    exec /bin/bash -l
else
    exec /bin/sh --login
fi
