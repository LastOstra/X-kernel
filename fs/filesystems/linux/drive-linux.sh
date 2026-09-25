#!/bin/sh
# drive-linux.sh —— 在真 Linux guest 里以 PID 1 身份跑 fio，结果写回 disk.img。
#
# 和 X-Kernel 侧 kext4/test/fio/drive.sh 的阶段一一对应：
#   drive.sh boot1  <->  phase=boot1   prepare + write（写侧基准 + 造读测试文件）
#   drive.sh read   <->  phase=read    冷缓存读，必须是"新的一次开机"
#   drive.sh boot2  <->  phase=boot2   nofsync（拆开 fsync 开销）+ blkdev（块层天花板）
#   （无 drive.sh 对应）  phase=serial  wserial + wsolo，补测串行/单作业口径；
#                       对标 KExt4 侧 run-fio-serial.sh 在 guest 里连跑的两个作业。
#
# 与 drive.sh 的两处实质差别：
#   1. 结果文件名是 out-linux-<job>.json，不碰 KExt4 那轮的 out-<job>.json 证据。
#   2. 关机前必须显式 sync：Linux 的 poweroff -f 是强制断电，不走 shutdown 流程、
#      不会 sync；而 X-Kernel 侧是靠 init 退出时内核 sync_filesystems() 兜底。
#
# 这个脚本由 run-fio-linux.sh 通过内核 cmdline 的 init= 挂成 PID 1，
# 跑完自己断电，所以宿主侧不需要交互投喂，也不用猜内核启动要多久。
#
# phase 的传递：内核会把 cmdline 里带 '=' 的未知参数当环境变量传给 init，
# 所以正常路径是直接读 $phase；读不到时再从 /proc/cmdline 里捞一遍兜底。
set -eu

BASE=/root/fiotest
FIO="$BASE/fio"

# init= 场景下 /proc /sys 还没挂，而 fio 要读 /proc/meminfo、/proc/cpuinfo，
# 不挂会直接失败。/dev 一般由 devtmpfs 自动挂载，这里再挂一次是无害的兜底。
mount -t proc proc /proc 2>/dev/null || true
mount -t sysfs sysfs /sys 2>/dev/null || true
mount -t devtmpfs dev /dev 2>/dev/null || true

PHASE="${phase:-}"
if [ -z "$PHASE" ]; then
    PHASE=$(sed -n 's/.* phase=\([^ ]*\).*/\1/p' /proc/cmdline 2>/dev/null || true)
fi
PHASE="${PHASE:-boot1}"

# 这些环境信息是用来和 X-Kernel 那轮对表的：内核版本、cmdline、挂载点、
# 块设备、fio 版本、CPU/内存。两边不一致的项就是对比里的干扰变量。
echo "LINUX_FIO_ENV phase=$PHASE"
uname -a || true
echo "cmdline: $(cat /proc/cmdline)"
echo "cpus: $(grep -c ^processor /proc/cpuinfo)  meminfo: $(grep MemTotal /proc/meminfo)"
grep -E ' / | /proc | /sys ' /proc/mounts || true
ls -l /dev/vda 2>/dev/null || true
"$FIO" --version

run_job() {
    job="$1"
    echo "FIO_START phase=$job"
    cd "$BASE"
    # 复用镜像里已有的 kext4-<job>.fio 作业文件（同一份字节，两边完全一致）。
    "$FIO" --output-format=json --output="$BASE/out-linux-$job.json" "$BASE/kext4-$job.fio"
    echo "FIO_DONE phase=$job rc=0"
    ls -l "$BASE/out-linux-$job.json"
    # JSON 必须真正落盘，否则宿主 debugfs dump 不到。
    sync
    echo "FIO_END phase=$job"
}

case "$PHASE" in
    boot1)
        run_job prepare
        run_job write
        echo "BOOT1_ALL_DONE"
        ;;
    read)
        run_job read
        echo "READ_ALL_DONE"
        ;;
    boot2)
        # nofsync 先跑；blkdev 失败不能连累上一项。
        run_job nofsync
        run_job blkdev || echo "FIO_FAILED phase=blkdev"
        echo "BOOT2_ALL_DONE"
        ;;
    serial)
        # 补测阶段：把并发写的 5 个作业改成 stonewall 串行（wserial），
        # 再跑一次零竞争的单作业（wsolo）。
        # 顺序照抄宿主侧 run-fio-host-serial.sh 的 PHASES=(wserial wsolo)，
        # 同序才能和宿主串行数字直接对表。
        # 一次开机里连跑是可以的：三个作业文件都带 unlink=1，
        # 各自收尾删文件，不存在前一项的残留影响后一项的可用空间。
        # nfserial 补「串行 + 完全不落盘」口径（fsync=0），
        # 与 KExt4 侧 drive.sh nfserial 对齐。
        # 已有结果的作业跳过：重跑本阶段不会覆盖 wserial/wsolo 的原始证据，
        # 只会补跑缺的项（新盘是全跑，补测盘只跑 nfserial）。
        for j in wserial wsolo nfserial; do
            if [ -f "$BASE/out-linux-$j.json" ]; then
                echo "SKIP_EXISTING phase=$j"
            else
                run_job "$j"
            fi
        done
        echo "SERIAL_ALL_DONE"
        ;;
    nftb)
        # kext4-nftb.fio：nofsync 的 time_based 变体（稳态纯缓冲写，30 秒/作业），
        # 与 KExt4 侧 drive.sh nftb 同口径；输出 out-linux-nftb.json。
        run_job nftb
        echo "NFTB_ALL_DONE"
        ;;
    dailyprep)
        # daily-v2 造数据文件。目录正常由 inject 时 debugfs 建好，mkdir 只是兜底。
        mkdir /root/fio-daily-v2 2>/dev/null || true
        run_job dailyprep
        echo "DAILYPRE_ALL_DONE"
        ;;
    dailyv2)
        # 与 X-Kernel 侧同口径：必须新开一次开机，暖缓存来自 pre_read=1
        # 而不是上一轮 prepare 的残留。
        mkdir /root/fio-daily-v2 2>/dev/null || true
        run_job dailyv2
        echo "DAILYV2_ALL_DONE"
        ;;
    selftest)
        # 链路自检：256 KiB 的微型写，只用来验证"注入 -> 跑 fio -> JSON 落盘
        # -> 宿主 dump -> parse"这条路通不通，不产生任何可比数据。
        # 作业用命令行参数拼，不往镜像里塞新 job 文件。
        echo "FIO_START phase=selftest"
        cd "$BASE"
        "$FIO" --name=selftest --ioengine=psync --direct=0 --thread \
            --rw=write --bs=64k --size=256k --fsync=4 \
            --filename="$BASE/lt-selftest" --unlink=1 \
            --output-format=json --output="$BASE/out-linux-selftest.json"
        echo "FIO_DONE phase=selftest rc=0"
        ls -l "$BASE/out-linux-selftest.json"
        sync
        echo "SELFTEST_ALL_DONE"
        ;;
    *)
        echo "用法: phase=boot1|read|boot2|serial|dailyprep|dailyv2|selftest" >&2
        exit 2
        ;;
esac

# 两次 sync：第一次把数据写进日志/落盘，第二次确保 sync 本身返回时已提交。
sync
sync
echo "LINUX_FIO_SHUTDOWN phase=$PHASE"
poweroff -f
