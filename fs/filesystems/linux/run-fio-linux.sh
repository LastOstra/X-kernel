#!/usr/bin/env bash
# run-fio-linux.sh —— 让真 Linux 在"同一台 VM、同一份 disk.img、同一个 fio、
# 同一批作业文件"上跑一遍，作为 KExt4 的同环境对照。
#
# 它取代的是 kext4/test/fio/run-fio-host.sh 那份"宿主直测"基线：宿主直测和
# guest 内 KExt4 之间隔着页缓存层数、virtio-blk、QEMU 后端、vCPU 调度等一堆
# 变量，两者相减说明不了文件系统本身的问题。本脚本把这些变量全部消掉，
# 唯一剩下的差异就是内核里的文件系统实现（Linux ext4 vs KExt4）。
#
# 子命令：
#   inject   备份 disk.img，记录 ext4 元数据基线，注入 drive-linux.sh
#   run      以 init=drive-linux.sh 启动 QEMU 跑一个阶段（boot1/read/boot2/serial/selftest）
#   all      依次跑 boot1 -> read -> boot2（三次开机，读侧才是冷缓存）
#   collect  从 disk.img dump out-linux-*.json，用 parse-fio.py 压成 CSV
#   collect-serial
#            同上，但只处理 serial 阶段的 wserial/wsolo，写独立的 linux-fio-serial.csv
#   verify   对比 inject 前后的 ext4 元数据（features/state/Mount count/日志序号）
#   restore  从备份还原 disk.img
#
# serial 是补测阶段，对标 KExt4 侧的 run-fio-serial.sh：把并发写的 5 个作业
# 改成 stonewall 串行（wserial），再跑零竞争的单作业（wsolo）。它的数据必须
# 落在 linux-fio-serial.csv 而不是 linux-fio.csv —— 两个 CSV 里都有
# seqwrite-4k:write 这一行，混在一个文件里就再也分不清是哪一轮的。
#
# 三条硬约束（前两条是为了和 X-Kernel 侧口径一致，第三条是为了注入生效）：
#   1. run 必须直写 disk.img（PERSIST=1）。run-linux.sh 默认的 snapshot=on 会把
#      写入导到一个创建后即 unlink 的临时 qcow2 overlay 里（落在 /tmp -> /var/tmp，
#      和 disk.img 甚至不是同一个分区），而 X-Kernel 侧是 format=raw 直写。
#      介质路径不同 -> 数据系统性失真，而且结果 JSON 也 dump 不回来。
#   2. 直写前先备份。安全靠备份，公平靠直写，两者不冲突。
#   3. inject 前先 e2fsck -fy 重放日志。debugfs 绕过 jbd2 直接改盘，而 guest 的
#      poweroff -f 是硬断电、必然留下未 checkpoint 的日志，下次挂载时内核重放
#      日志会把注入覆盖回旧版本。实测踩过：宿主 dump 校验一切正常，guest 里跑的
#      却是上一版 drive-linux.sh，phase 不认识 -> exit 2 打死 PID 1 -> Kernel panic。
#
# 沙箱里跑不了 KVM（没有 /dev/kvm），所以 run/all 需要在宿主真实终端执行；
# 只想验证脚本链路时用 `run selftest --tcg`（256 KiB 微型写，几分钟）。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
KEXT4_FIO="$REPO/fs/filesystems/kext4/test/fio"
RESULTS="$(cd "$KEXT4_FIO/.." && pwd)/results"

IMG="${IMG:-$REPO/disk.img}"
BAK="${BAK:-$IMG.bak-linux-fio}"
GUEST_DIR="/root/fiotest"
DRIVE_SH="$HERE/drive-linux.sh"

# 开机批次（与 kext4/test/fio/drive.sh 的 boot1/read/boot2 对应）
BOOTS=(boot1 read boot2)
# 会产生 out-linux-<job>.json 的作业（与 run-fio-guest.sh 的 PHASES 同源）
JOBS=(prepare write read nofsync blkdev)
# daily-v2 是「暖缓存 + time_based + 混合读写」口径，与常规五批不同口径，
# 结果走独立的 linux-fio-daily.csv（见 collect-daily）。
DAILY_JOBS=(dailyprep dailyv2)
# 镜像里必须已经存在的文件（由 run-fio-guest.sh inject 注入，本脚本复用）
NEEDED_IN_IMG=(fio kext4-prepare.fio kext4-write.fio kext4-read.fio
               kext4-nofsync.fio kext4-blkdev.fio)
# daily 阶段需要的文件同样由 run-fio-guest.sh inject 注入，缺了只提示不拦
# （和 serial 一个待遇：不影响 boot1/read/boot2）。
DAILY_IN_IMG=(kext4-dailyprep.fio kext4-dailyv2.fio)
# serial 补测阶段的作业（与 kext4/test/fio/run-fio-serial.sh 的 PHASES 同源同序）。
# nfserial 是「串行 + 完全不落盘」补测（fsync=0），作业名带 -nf 后缀，
# 与 wserial 的 seqwrite-* 不撞名，可以进同一张 linux-fio-serial.csv。
SERIAL_JOBS=(wserial wsolo nfserial)
# 这三个作业文件由 run-fio-serial.sh inject 放进镜像，不在 run-fio-guest.sh 的
# 注入清单里，所以单独检查、单独给指引，不塞进 NEEDED_IN_IMG。
SERIAL_IN_IMG=(kext4-wserial.fio kext4-wsolo.fio kext4-nfserial.fio)

need() {
    command -v "$1" >/dev/null 2>&1 || { echo "[linux-fio] 缺少工具：$1" >&2; exit 1; }
}

dbw() { # 以读写方式执行一组 debugfs 命令（同 run-fio-guest.sh 的做法）
    local cf; cf="$(mktemp)"
    printf '%s\n' "$1" > "$cf"
    debugfs -w -f "$cf" "$IMG"
    local rc=$?
    rm -f "$cf"
    return $rc
}

guest_listing() {
    debugfs -R "ls $GUEST_DIR" "$IMG" 2>/dev/null | tr -s ' \n' '  '
}

check_serial_jobs() { # serial 阶段的两个作业文件在不在镜像里
    local listing; listing=" $(guest_listing) "
    local missing=() f
    for f in "${SERIAL_IN_IMG[@]}"; do
        case "$listing" in
            *" $f "*) ;;
            *) missing+=("$f") ;;
        esac
    done
    [ "${#missing[@]}" -eq 0 ] && return 0
    echo "[linux-fio] serial 阶段缺作业文件：${missing[*]}" >&2
    echo "[linux-fio] 先执行：$KEXT4_FIO/run-fio-serial.sh inject" >&2
    return 1
}

check_daily_jobs() { # daily 阶段的作业文件与数据目录在不在镜像里
    local listing; listing=" $(guest_listing) "
    local missing=() f
    for f in "${DAILY_IN_IMG[@]}"; do
        case "$listing" in
            *" $f "*) ;;
            *) missing+=("$f") ;;
        esac
    done
    [ "${#missing[@]}" -eq 0 ] && return 0
    echo "[linux-fio] daily 阶段缺作业文件：${missing[*]}" >&2
    echo "[linux-fio] 先执行：$KEXT4_FIO/run-fio-guest.sh inject" >&2
    return 1
}

check_daily_dir() { # /root/fio-daily-v2 目录在不在（prepare 要往里写数据文件）
    debugfs -R "stat /root/fio-daily-v2" "$IMG" >/dev/null 2>&1 && return 0
    echo "[linux-fio] 镜像里没有 /root/fio-daily-v2 目录" >&2
    echo "[linux-fio] 先执行：$KEXT4_FIO/run-fio-guest.sh inject（inject 会顺带建目录）" >&2
    return 1
}

check_nftb_job() { # nftb 阶段的作业文件在不在镜像里
    case " $(guest_listing) " in
        *" kext4-nftb.fio "*) return 0 ;;
    esac
    echo "[linux-fio] 镜像里缺 kext4-nftb.fio" >&2
    echo "[linux-fio] 先执行：$KEXT4_FIO/run-fio-guest.sh inject" >&2
    return 1
}

check_img() {
    [ -f "$IMG" ] || { echo "[linux-fio] 找不到镜像 $IMG" >&2; exit 1; }
    [ -b "$IMG" ] && { echo "[linux-fio] $IMG 是块设备，拒绝操作" >&2; exit 1; }
    return 0
}

sb_features() { # ext4 超级块关键字段，用于前后对比
    dumpe2fs -h "$IMG" 2>/dev/null |
        grep -E 'Filesystem (UUID|volume name|features|state)|Mount count|Maximum mount count|Last mount time|Journal sequence|Block size|Inode count' || true
}

do_inject() {
    need debugfs
    need dumpe2fs
    check_img
    [ -f "$DRIVE_SH" ] || { echo "[linux-fio] 找不到 $DRIVE_SH" >&2; exit 1; }

    # 备份：直写会改镜像（日志重放、超级块更新、fio 测试文件），有备份就敢直写。
    if [ ! -f "$BAK" ]; then
        cp --sparse=always "$IMG" "$BAK"
        echo "[linux-fio] 已备份 -> $BAK ($(stat -c %s "$BAK") 字节)" >&2
    else
        echo "[linux-fio] 备份已存在，跳过：$BAK" >&2
    fi

    mkdir -p "$RESULTS"
    # 注入前必须先把日志重放干净：debugfs 是绕过 jbd2 直接改磁盘的，如果 journal
    # 里还压着未 checkpoint 的事务，下一次挂载时内核会重放日志，把 debugfs 刚写的
    # inode/目录项覆盖回旧版本。guest 侧 poweroff -f 是硬断电，每轮跑完都必然留下
    # 未 checkpoint 的日志，所以"跑过一轮 Linux 再 inject"一定会踩这个坑：宿主侧
    # dump 出来看注入是成功的，guest 里跑的却仍是上一版脚本。
    # e2fsck -fy 顺带修掉 debugfs 留下的位图/可用计数不一致。
    need e2fsck
    echo "[linux-fio] e2fsck -fy：重放日志并修正计数，确保下面的注入不会被回滚" >&2
    local fsck_rc=0
    e2fsck -fy "$IMG" >&2 || fsck_rc=$?
    case "$fsck_rc" in
        # 0=本来就干净 1=已修正 2=已修正（建议重启），都算正常
        0|1|2) ;;
        *) echo "[linux-fio] e2fsck 退出码 $fsck_rc（>=4 表示仍有未修正错误），中止注入" >&2
           echo "[linux-fio] 需要时用 $0 restore yes 从备份还原后重试" >&2
           exit 1 ;;
    esac

    # 基线只记一次。它是"真 Linux 动过镜像之前"的状态；为了更新 drive-linux.sh
    # 而重复 inject 时若把它冲掉，verify 就变成拿现状和现状比，等于失去证据。
    if [ -s "$RESULTS/linux-img-before.txt" ]; then
        echo "[linux-fio] ext4 基线已存在，保留不动：$RESULTS/linux-img-before.txt" >&2
    else
        sb_features > "$RESULTS/linux-img-before.txt"
        echo "[linux-fio] ext4 基线已记录 -> $RESULTS/linux-img-before.txt" >&2
    fi

    # 作业文件和 fio 二进制是 run-fio-guest.sh inject 放进去的，这里只检查不注入。
    local listing; listing="$(guest_listing)"
    local missing=()
    for f in "${NEEDED_IN_IMG[@]}"; do
        case " $listing " in
            *" $f "*) ;;
            *) missing+=("$f") ;;
        esac
    done
    if [ "${#missing[@]}" -gt 0 ]; then
        echo "[linux-fio] 镜像里缺：${missing[*]}" >&2
        echo "[linux-fio] 先执行：$KEXT4_FIO/run-fio-guest.sh inject" >&2
        exit 1
    fi
    # serial 是补测阶段，缺了不影响 boot1/read/boot2，所以这里只提示不拦。
    check_serial_jobs || echo "[linux-fio] 提示：补齐后才能跑 run serial" >&2
    # daily 同理：常规三批不依赖它，只提示。
    check_daily_jobs || echo "[linux-fio] 提示：补齐后才能跑 run dailyprep/dailyv2" >&2
    check_daily_dir || echo "[linux-fio] 提示：缺目录会影响 dailyprep 写数据文件" >&2

    # debugfs 的 write 用源文件名当目标名，先 staging 成想要的名字。
    local stage; stage="$(mktemp -d)"
    cp "$DRIVE_SH" "$stage/drive-linux.sh"
    chmod 755 "$stage/drive-linux.sh"
    # mode 必须带 regular 位 0100000，否则 0755 会把文件类型字段清掉。
    dbw "rm $GUEST_DIR/drive-linux.sh
write $stage/drive-linux.sh $GUEST_DIR/drive-linux.sh
sif $GUEST_DIR/drive-linux.sh mode 0100755" >/dev/null
    rm -rf "$stage"

    echo "[linux-fio] 注入完成，guest 内可见：" >&2
    debugfs -R "ls -l $GUEST_DIR" "$IMG" 2>/dev/null
    cat >&2 <<EOF

下一步在宿主真实终端里执行（沙箱没有 /dev/kvm）：
  cd $HERE
  ./run-fio-linux.sh all
  ./run-fio-linux.sh collect
  ./run-fio-linux.sh verify

补测串行/单作业口径（对标 kext4/test/fio/run-fio-serial.sh）：
  ./run-fio-linux.sh run serial
  ./run-fio-linux.sh collect-serial
EOF
}

require_backup() {
    [ -f "$BAK" ] || {
        echo "[linux-fio] 直写前必须先备份，请先执行：$0 inject" >&2
        exit 1
    }
}

marker_for() {
    case "$1" in
        boot1) echo "BOOT1_ALL_DONE" ;;
        read) echo "READ_ALL_DONE" ;;
        boot2) echo "BOOT2_ALL_DONE" ;;
        serial) echo "SERIAL_ALL_DONE" ;;
        nftb) echo "NFTB_ALL_DONE" ;;
        dailyprep) echo "DAILYPRE_ALL_DONE" ;;
        dailyv2) echo "DAILYV2_ALL_DONE" ;;
        selftest) echo "SELFTEST_ALL_DONE" ;;
        *) echo "" ;;
    esac
}

run_one_boot() {
    local boot="$1"; shift
    local port=$(( ${HOSTFWD_PORT:-61005} + BOOT_INDEX ))
    local log="$RESULTS/linux-$boot.console.log"
    local marker; marker="$(marker_for "$boot")"

    echo "[linux-fio] ===== 开机批次 $boot（phase=$boot，直写 $IMG）=====" >&2
    mkdir -p "$RESULTS"
    # init= 让内核直接把 drive-linux.sh 当 PID 1 跑，跑完自己 poweroff -f，
    # 宿主侧无需交互投喂，也不用猜内核启动要多久。
    # < /dev/null：guest 侧不读 stdin，避免继承终端把用户输入吃进去。
    # DISK_IMG="$IMG"：必须显式传，否则 run-linux.sh 会回退到它自己的默认
    # $REPO/disk.img（原始镜像），和 inject 注入的副本不是同一份 -> init ENOENT(-2)。
    PERSIST=1 HOSTFWD_PORT="$port" DISK_IMG="$IMG" \
    EXTRA_APPEND=" init=$GUEST_DIR/drive-linux.sh phase=$boot" \
        "$HERE/run-linux.sh" "$@" < /dev/null 2>&1 | tee "$log" || true

    if [ -n "$marker" ] && grep -q "$marker" "$log" && grep -q "LINUX_FIO_SHUTDOWN" "$log"; then
        echo "[linux-fio] $boot 完成 -> $log" >&2
    else
        echo "[linux-fio] $boot 没看到完成标记（期望 $marker），请看 $log" >&2
        return 1
    fi
}

do_run() {
    need debugfs
    check_img
    require_backup

    local passthru=() boots=()
    for a in "$@"; do
        case "$a" in
            --*) passthru+=("$a") ;;
            *) boots+=("$a") ;;
        esac
    done
    [ "${#boots[@]}" -gt 0 ] || { echo "[linux-fio] 用法: $0 run {boot1|read|boot2|serial|dailyprep|dailyv2|selftest|all} [--tcg]" >&2; exit 2; }
    if [ "${boots[0]}" = "all" ]; then
        # all 只覆盖常规三批；serial 和 daily 是补测，要单独点名，避免重跑 all 时
        # 顺手把上一轮的补测数据覆盖掉。
        boots=("${BOOTS[@]}")
    fi

    # 确认 guest 侧脚本已经在镜像里
    case " $(guest_listing) " in
        *" drive-linux.sh "*) ;;
        *) echo "[linux-fio] 镜像里没有 drive-linux.sh，请先执行：$0 inject" >&2; exit 1 ;;
    esac
    for b in "${boots[@]}"; do
        case "$b" in
            serial) check_serial_jobs || exit 1 ;;
            nftb) check_nftb_job || exit 1 ;;
            dailyprep|dailyv2)
                check_daily_jobs || exit 1
                check_daily_dir || exit 1
                ;;
        esac
    done

    BOOT_INDEX=0
    local b
    for b in "${boots[@]}"; do
        run_one_boot "$b" ${passthru[@]+"${passthru[@]}"}
        BOOT_INDEX=$((BOOT_INDEX + 1))
    done
}

do_collect() {
    need debugfs
    need python3
    check_img
    mkdir -p "$RESULTS"

    local jobs=("$@")
    [ "${#jobs[@]}" -gt 0 ] || jobs=("${JOBS[@]}")

    local got=() j out
    for j in "${jobs[@]}"; do
        out="$RESULTS/linux-guest-$j.json"
        rm -f "$out"
        if debugfs -R "dump $GUEST_DIR/out-linux-$j.json $out" "$IMG" 2>/dev/null && [ -s "$out" ]; then
            echo "[linux-fio] 取回 out-linux-$j.json ($(stat -c %s "$out") 字节)" >&2
            got+=("$out")
        else
            rm -f "$out"
            echo "[linux-fio] 没有 out-linux-$j.json（这个阶段还没跑？）" >&2
        fi
    done
    if [ "${#got[@]}" -lt "${#jobs[@]}" ]; then
        # debugfs 不读 journal。guest 是 poweroff -f 硬断电，结果文件可能还压在
        # 日志里没 checkpoint，这时 dump 出来就是空的或者干脆没有这个 inode。
        echo "[linux-fio] 提示：有结果没取到。若确认 guest 跑完了，先 e2fsck -fy $IMG 重放日志再 collect" >&2
    fi
    [ "${#got[@]}" -gt 0 ] || { echo "[linux-fio] 没有任何结果可解析" >&2; exit 1; }

    python3 "$KEXT4_FIO/parse-fio.py" linux-ext4-guest "${got[@]}" \
        > "$RESULTS/linux-fio.csv"
    echo "[linux-fio] -> $RESULTS/linux-fio.csv" >&2
    column -s, -t "$RESULTS/linux-fio.csv"
}

do_collect_serial() {
    need debugfs
    need python3
    check_img
    mkdir -p "$RESULTS"

    local got=() j out
    for j in "${SERIAL_JOBS[@]}"; do
        out="$RESULTS/linux-guest-$j.json"
        rm -f "$out"
        if debugfs -R "dump $GUEST_DIR/out-linux-$j.json $out" "$IMG" 2>/dev/null && [ -s "$out" ]; then
            echo "[linux-fio] 取回 out-linux-$j.json ($(stat -c %s "$out") 字节)" >&2
            got+=("$out")
        else
            rm -f "$out"
            echo "[linux-fio] 没有 out-linux-$j.json（serial 阶段跑过吗？）" >&2
        fi
    done
    if [ "${#got[@]}" -lt "${#SERIAL_JOBS[@]}" ]; then
        echo "[linux-fio] 提示：有结果没取到。若确认 guest 跑完了，先 e2fsck -fy $IMG 重放日志再 collect-serial" >&2
    fi
    [ "${#got[@]}" -gt 0 ] || { echo "[linux-fio] 没有任何结果可解析" >&2; exit 1; }

    # 只喂本轮 dump 出来的文件，不用 linux-guest-w*.json 通配：那个通配会把
    # 并发版的 linux-guest-write.json 一起吞进来，同名作业出现两行再也分不开。
    python3 "$KEXT4_FIO/parse-fio.py" linux-ext4-guest-serial "${got[@]}" \
        > "$RESULTS/linux-fio-serial.csv"
    echo "[linux-fio] 吞吐 -> $RESULTS/linux-fio-serial.csv" >&2
    column -s, -t "$RESULTS/linux-fio-serial.csv"

    # 六路对照：KExt4 三种口径 vs Linux 三种口径，同一台 VM、同一份镜像、同一批作业。
    # KExt4 串行取 guest-wserial2.json（Run A，与 run-fio-host-serial.sh 对表用的是同一份）；
    # guest-wserial.json 是首跑，带冷日志/首次分配的抖动，只留作参考不进这张表。
    python3 - "$RESULTS" <<'PY'
import json, os, sys

results = sys.argv[1]
sources = [
    ("KExt4 并发",   "guest-write.json"),
    ("KExt4 串行A",  "guest-wserial2.json"),
    ("KExt4 单作业", "guest-wsolo.json"),
    ("Linux 并发",   "linux-guest-write.json"),
    ("Linux 串行",   "linux-guest-wserial.json"),
    ("Linux 单作业", "linux-guest-wsolo.json"),
]


def ms(v):
    return "-" if not v else f"{v / 1e6:.3f}ms"


print(f"{'来源':<14} {'作业':<18} {'BW MiB/s':>9} {'W p50':>10} "
      f"{'W max':>11} {'S p50':>11} {'S max':>11}")
print("-" * 92)
for label, name in sources:
    path = os.path.join(results, name)
    if not os.path.exists(path):
        print(f"{label:<14} （缺 {name}，尚未取回）")
        continue
    doc = json.load(open(path, encoding="utf-8"))
    for job in doc["jobs"]:
        w = job.get("write") or {}
        clat = w.get("clat_ns") or {}
        # fio 3.36 的 sync 统计只有 lat_ns，没有 total_lat_ns（write 侧才是 clat_ns）。
        sync = job.get("sync") or {}
        s = sync.get("lat_ns") or sync.get("total_lat_ns") or {}
        wp = (clat.get("percentile") or {}).get("50.000000", 0)
        sp = (s.get("percentile") or {}).get("50.000000", 0)
        bw = (w.get("bw", 0) or 0) / 1024.0
        print(f"{label:<14} {job['jobname']:<18} {bw:>9.2f} {ms(wp):>10} "
              f"{ms(clat.get('max')):>11} {ms(sp):>11} {ms(s.get('max')):>11}")
    print()
PY
}

do_collect_daily() {
    need debugfs
    need python3
    check_img
    mkdir -p "$RESULTS"

    local got=() j out
    for j in "${DAILY_JOBS[@]}"; do
        out="$RESULTS/linux-guest-$j.json"
        rm -f "$out"
        if debugfs -R "dump $GUEST_DIR/out-linux-$j.json $out" "$IMG" 2>/dev/null && [ -s "$out" ]; then
            echo "[linux-fio] 取回 out-linux-$j.json ($(stat -c %s "$out") 字节)" >&2
            got+=("$out")
        else
            rm -f "$out"
            echo "[linux-fio] 没有 out-linux-$j.json（daily 阶段跑过吗？）" >&2
        fi
    done
    if [ "${#got[@]}" -lt "${#DAILY_JOBS[@]}" ]; then
        echo "[linux-fio] 提示：有结果没取到。若确认 guest 跑完了，先 e2fsck -fy $IMG 重放日志再 collect-daily" >&2
    fi
    [ "${#got[@]}" -gt 0 ] || { echo "[linux-fio] 没有任何结果可解析" >&2; exit 1; }

    # 独立 CSV：daily 是暖缓存 + time_based 口径，混进 linux-fio.csv 就没法区分了。
    python3 "$KEXT4_FIO/parse-fio.py" linux-ext4-guest-daily "${got[@]}" \
        > "$RESULTS/linux-fio-daily.csv"
    echo "[linux-fio] -> $RESULTS/linux-fio-daily.csv" >&2
    column -s, -t "$RESULTS/linux-fio-daily.csv"
}

do_collect_nftb() {
    need debugfs
    need python3
    check_img
    mkdir -p "$RESULTS"

    local out="$RESULTS/linux-guest-nftb.json"
    rm -f "$out"
    if debugfs -R "dump $GUEST_DIR/out-linux-nftb.json $out" "$IMG" 2>/dev/null && [ -s "$out" ]; then
        echo "[linux-fio] 取回 out-linux-nftb.json ($(stat -c %s "$out") 字节)" >&2
    else
        rm -f "$out"
        echo "[linux-fio] 没有 out-linux-nftb.json。若确认 guest 跑完了，先 e2fsck -fy $IMG 重放日志再 collect-nftb" >&2
        exit 1
    fi
    # 独立 CSV：nftb 是 time_based 稳态口径，与 serial/daily 都不同，不能混表。
    python3 "$KEXT4_FIO/parse-fio.py" linux-ext4-guest-nftb "$out" \
        > "$RESULTS/linux-fio-nftb.csv"
    echo "[linux-fio] -> $RESULTS/linux-fio-nftb.csv" >&2
    column -s, -t "$RESULTS/linux-fio-nftb.csv"
}

do_verify() {
    need dumpe2fs
    check_img
    local before="$RESULTS/linux-img-before.txt" after
    after="$(mktemp)"
    sb_features > "$after"
    echo "[linux-fio] inject 时记录的基线：" >&2
    if [ -f "$before" ]; then
        cat "$before" >&2
    else
        echo "(没有基线文件 $before)" >&2
    fi
    echo "[linux-fio] 当前：" >&2
    cat "$after" >&2
    # 用临时文件而不是 <(...)：process substitution 依赖 /dev/fd，受限环境里不一定可用。
    echo "[linux-fio] 差异（-=基线 +=当前）：" >&2
    if [ -f "$before" ]; then
        diff -u "$before" "$after" >&2 || true
    fi
    rm -f "$after"
    cat <<EOF

还要验收一件事：真 Linux rw 挂载过的镜像，KExt4 是否仍然挂得上。
在宿主真实终端里：
  cd $REPO
  cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig
  make run ACCEL=y
  # 起来后在串口 shell 里确认根文件系统正常（能 ls / 、能跑 /root/fiotest/fio --version）
挂不上就用 $0 restore 还原，再决定下一步。
EOF
}

do_restore() {
    check_img
    [ -f "$BAK" ] || { echo "[linux-fio] 没有备份 $BAK" >&2; exit 1; }
    [ "${1:-}" = "yes" ] || {
        echo "[linux-fio] 这会覆盖 $IMG。确认请执行：$0 restore yes" >&2
        exit 2
    }
    cp --sparse=always "$BAK" "$IMG"
    echo "[linux-fio] 已从 $BAK 还原 $IMG" >&2
    sb_features >&2
}

case "${1:-}" in
    inject) shift; do_inject "$@" ;;
    run) shift; do_run "$@" ;;
    all) shift; do_run all "$@" ;;
    collect) shift; do_collect "$@" ;;
    collect-serial) shift; do_collect_serial "$@" ;;
    collect-daily) shift; do_collect_daily "$@" ;;
    collect-nftb) shift; do_collect_nftb "$@" ;;
    verify) shift; do_verify "$@" ;;
    restore) shift; do_restore "$@" ;;
    *) echo "用法: $0 {inject|run <boot1|read|boot2|serial|nftb|dailyprep|dailyv2|selftest|all>|all|collect|collect-serial|collect-daily|collect-nftb|verify|restore}" >&2; exit 2 ;;
esac
