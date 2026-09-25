#!/bin/sh
# drive.sh —— 在 X-Kernel guest 内部跑 fio，把 JSON 结果写在自己的盘上。
#
# 用法（guest 串口 shell 里）：
#   开机1:  sh /root/fiotest/drive.sh boot1     # 写侧基准 + 造读测试文件
#           exit                                # init 退出 -> 内核 sync -> 断电
#   开机2:  sh /root/fiotest/drive.sh read      # 读侧基准（冷缓存）
#           exit
#   开机3:  sh /root/fiotest/drive.sh boot2     # 无 fsync 写 + /dev/vda 读天花板
#           exit
#   开机4:  sh /root/fiotest/drive.sh dailyprep # daily-v2：造 2 个 32 MiB 数据文件
#           exit
#   开机5:  sh /root/fiotest/drive.sh dailyv2   # daily-v2 主测（暖缓存 + time_based + 混合读写）
#           exit
#
# 也可以单独跑某个 job：drive.sh write / prepare / read / nofsync / blkdev /
#   dailyprep / dailyv2 / nfserial（串行+完全不落盘的补测，需先注入
#   kext4-nfserial.fio：run-fio-serial.sh inject）
#
# 为什么读侧必须换一次开机：X-Kernel 里没有可用的丢缓存原语
# （posix_fadvise / 非 DONTNEED 的 madvise / sync_file_range 基本都是 Ok(0)
# no-op），fio 的 invalidate=1 和 drop_caches 都不会真正把页缓存丢掉。
# 同一次开机里先写后读，读出来的是 page cache 命中，不是 KExt4 读盘性能。
# 重新开机是唯一可靠的冷缓存手段。
#
# 为什么结果写盘而不是打印到串口：init 退出时内核会 sync_filesystems()
# + detach_tree() + power_off()，所以文件能安全落到 disk.img，
# 宿主再用 debugfs 取回。串口只有 115200，传 JSON 太慢。
set -eu

BASE=/root/fiotest
FIO="$BASE/fio"
PHASE="${1:-boot1}"

run_job() {
    job="$1"
    echo "FIO_START phase=$job"
    cd "$BASE"
    "$FIO" --output-format=json --output="$BASE/out-$job.json" "$BASE/kext4-$job.fio"
    echo "FIO_DONE phase=$job rc=0"
    ls -l "$BASE/out-$job.json"
    echo "FIO_END phase=$job"
}

case "$PHASE" in
    boot1)
        echo "=== boot1: env ==="
        mount | grep -E ' / | /root ' || true
        uname -a 2>/dev/null || true
        ls -l /dev/vda 2>/dev/null || true
        run_job prepare
        run_job write
        echo "BOOT1_ALL_DONE"
        ;;
    boot2)
        # nofsync 先跑：它才是这一轮最重要的数据。
        run_job nofsync
        # blkdev 依赖 guest 能对 /dev/vda 做 pread，不支持也不能连累上一项。
        run_job blkdev || echo "FIO_FAILED phase=blkdev"
        echo "BOOT2_ALL_DONE"
        ;;
    dailyprep)
        # 目录正常由 inject 时 debugfs 建好，这里的 mkdir 只是兜底（guest 没有
        # mkdir 命令也无害）。
        mkdir /root/fio-daily-v2 2>/dev/null || true
        run_job dailyprep
        echo "DAILYPRE_ALL_DONE"
        ;;
    dailyv2)
        # 必须新开一次开机：和 prepare 同一次开机里跑，暖缓存来自 prepare 的残留
        # 而不是 pre_read=1 暖的，口径就和 harness 侧对不上了。
        mkdir /root/fio-daily-v2 2>/dev/null || true
        run_job dailyv2
        echo "DAILYV2_ALL_DONE"
        ;;
    prepare | write | read | nofsync | blkdev | nfserial)
        # nfserial：串行 + 完全不落盘（fsync=0）补测，补上 ANALYSIS §4.4
        # 记录的 guest 侧缺口；输出 out-nfserial.json，不覆盖任何旧证据。
        run_job "$PHASE"
        ;;
    nftb)
        # nofsync 的 time_based 变体（kext4-nftb.fio）：把纯缓冲写从"冷突发"
        # 改成"稳态覆盖"，与 dailyv2 的 seq-write-* 同口径。输出 out-nftb.json，
        # 不覆盖 out-nofsync.json（那是无 time_based 的原始证据）。
        echo "FIO_START phase=nftb"
        cd "$BASE"
        "$FIO" --output-format=json --output="$BASE/out-nftb.json" "$BASE/kext4-nftb.fio"
        echo "FIO_DONE phase=nftb rc=0"
        ls -l "$BASE/out-nftb.json"
        echo "NFTB_ALL_DONE"
        ;;
    *)
        echo "用法: sh $0 [boot1|boot2|prepare|write|read|nofsync|blkdev|dailyprep|dailyv2|nfserial|nftb]" >&2
        exit 2
        ;;
esac
