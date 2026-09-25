#!/usr/bin/env bash
# run-fio-guest.sh —— 把静态 fio 和 job 注入 disk.img，并在关机后取回结果。
#
# 子命令：
#   inject   备份 disk.img，写入 fio / drive.sh / *.fio
#   clean    删掉 guest 里上一次跑出来的 out-*.json 和测试文件（重跑前用）
#   collect  从 disk.img 里 dump 出 out-*.json 并用 parse-fio.py 压成 CSV
#   collect-daily
#            同上，但只处理 daily-v2 的 dailyprep/dailyv2，写独立的 guest-fio-daily.csv
#   collect-nftb
#            只处理 nftb（nofsync 的 time_based 稳态变体），写独立的 guest-fio-nftb.csv
#
# 为什么用 debugfs 而不是 mount：Trae 沙箱屏蔽了 /dev，loop 设备挂载不可用，
# 而且 debugfs 直接改 ext4 元数据不需要提权、不会污染宿主挂载表。
# disk.img 本身是 KExt4 挂在 guest 根上的那份 ext4 镜像（64bit ext4，
# debugfs 可读写）。
#
# 注意：inject/collect 之间不能让 guest 和宿主同时写这个镜像。
# 跑 guest 前务必先 collect（如果上一轮还没收），并确保 QEMU 已退出。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../../../.." && pwd)"
IMG="${IMG:-$REPO/disk.img}"
FIO_BIN="${FIO_BIN:-/tmp/fioget/fio-fio-3.36/fio}"
RESULTS="$HERE/../results"
GUEST_DIR="/root/fiotest"
# fio 静态二进制带 debug_info 有 6.6 MiB，strip 后小得多，注入也快。
STRIPPED="/tmp/fio-guest-stripped"

JOBS=(kext4-write.fio kext4-prepare.fio kext4-read.fio \
      kext4-nofsync.fio kext4-blkdev.fio \
      kext4-dailyprep.fio kext4-dailyv2.fio kext4-nftb.fio)
# guest 侧实际产生 out-*.json 的阶段；clean 清理两份列表的并集。
PHASES=(write prepare read nofsync blkdev)
# daily-v2 是「暖缓存 + time_based + 混合读写」口径，和上面五批不同口径，
# 结果走独立的 guest-fio-daily.csv，不混进 guest-fio.csv（见 collect-daily）。
DAILY_PHASES=(dailyprep dailyv2)
# nofsync 作业写的测试文件；blkdev 只读 /dev/vda，不产生文件。
TEST_FILES=(r4k r16k r64k r128k w4k w16k w64k w128k rw4k
            nf4k nf16k nf64k nf128k nfrw4k fio-guest-stripped)
# daily-v2 的数据文件在 /root/fio-daily-v2 下，不在 $GUEST_DIR，清理单独处理。
DAILY_DIR=/root/fio-daily-v2
DAILY_FILES=(data.single data.concurrent)

need() {
    command -v "$1" >/dev/null 2>&1 || { echo "[guest] 缺少工具：$1" >&2; exit 1; }
}

dbw() { # 以读写方式执行一组 debugfs 命令
    # 用临时文件而不是 <(printf ...)：process substitution 依赖 /dev/fd，
    # 在受限环境里不一定可用。
    local cf; cf="$(mktemp)"
    printf '%s\n' "$1" > "$cf"
    debugfs -w -f "$cf" "$IMG"
    local rc=$?
    rm -f "$cf"
    return $rc
}

prepare_bin() {
    if [ ! -x "$STRIPPED" ]; then
        local strip_bin=""
        for c in aarch64-linux-musl-strip llvm-strip strip; do
            command -v "$c" >/dev/null 2>&1 && { strip_bin="$c"; break; }
        done
        if [ -n "$strip_bin" ]; then
            "$strip_bin" -o "$STRIPPED" "$FIO_BIN"
            echo "[guest] fio 已 strip: $(stat -c %s "$FIO_BIN") -> $(stat -c %s "$STRIPPED") 字节" >&2
        else
            cp "$FIO_BIN" "$STRIPPED"
            echo "[guest] 找不到 strip 工具，注入未 strip 的 fio" >&2
        fi
    fi
}

do_inject() {
    need debugfs
    [ -b "$IMG" ] && { echo "[guest] $IMG 是块设备，拒绝操作" >&2; exit 1; }
    [ -f "$IMG" ] || { echo "[guest] 找不到镜像 $IMG" >&2; exit 1; }
    # 宿主上可以没有原始二进制：只要 strip 版本还在（比如上次从镜像里
    # dump 回来的），就直接复用，不必重新生成。
    if [ ! -x "$STRIPPED" ]; then
        [ -x "$FIO_BIN" ] || { echo "[guest] 找不到 fio：$FIO_BIN（也没有 $STRIPPED）" >&2; exit 1; }
    fi

    if [ ! -f "$IMG.bak-fio" ]; then
        cp --sparse=always "$IMG" "$IMG.bak-fio"
        echo "[guest] 已备份 -> $IMG.bak-fio" >&2
    else
        echo "[guest] 备份已存在，跳过：$IMG.bak-fio" >&2
    fi

    prepare_bin

    # debugfs 的 write 会把宿主源文件名当作目标名，所以先按 guest 里想要的
    # 名字做一次 staging（fio 在宿主上叫 fio-guest-stripped）。
    STAGE="/tmp/fiotest-stage"
    rm -rf "$STAGE" && mkdir -p "$STAGE"
    cp "$STRIPPED" "$STAGE/fio"
    cp "$HERE/drive.sh" "${JOBS[@]/#/$HERE/}" "$STAGE/"
    chmod 755 "$STAGE/fio" "$STAGE/drive.sh"
    chmod 644 "$STAGE"/kext4-*.fio

    # 注意：debugfs 的 rm 不接受 -f，写 -f 会被当成 Usage 错误并且会让后面的
    # write 用错目标名；文件不存在时 rm 的报错是无害的（debugfs 会继续执行）。
    # $DAILY_DIR 在这里就建好：guest 的 sh 不一定有 mkdir 命令，
    # 而 daily-v2 的 allow_file_create=0 要求目录必须事先存在。
    local cmds="mkdir $GUEST_DIR
mkdir $DAILY_DIR"
    for f in "$STAGE"/*; do
        local base; base="$(basename "$f")"
        cmds+="
rm $GUEST_DIR/$base
write $f $GUEST_DIR/$base"
    done
    # write 会沿用源文件的 mode，这里再显式设一次，mode 必须带上 regular 位
    # 0100000，否则 0755 会把文件类型字段清掉。
    cmds+="
sif $GUEST_DIR/fio mode 0100755
sif $GUEST_DIR/drive.sh mode 0100755"

    dbw "$cmds" >/dev/null
    echo "[guest] 注入完成，guest 内可见：" >&2
    debugfs -R "ls -l $GUEST_DIR" "$IMG" 2>/dev/null
    cat >&2 <<EOF

下一步（必须在真实终端里做，Trae 沙箱看不到 /dev/kvm）：
  cd $REPO
  cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig
  make run ACCEL=y
  # 启动完在串口 shell 里输入：
  #   sh /root/fiotest/drive.sh boot1     # prepare + write
  #   exit            # init 退出会 sync 并断电
  # 再开机一次（冷缓存读）：
  #   make run ACCEL=y
  #   sh /root/fiotest/drive.sh read
  #   exit
  # 第三次开机（fsync 解耦 + 块层读天花板）：
  #   make run ACCEL=y
  #   sh /root/fiotest/drive.sh boot2
  #   exit
  # 第四次开机（daily-v2 造数据文件）：
  #   make run ACCEL=y
  #   sh /root/fiotest/drive.sh dailyprep
  #   exit
  # 第五次开机（daily-v2 主测，暖缓存+混合读写+两档fsync+并发，约 6-8 分钟）：
  #   make run ACCEL=y
  #   sh /root/fiotest/drive.sh dailyv2
  #   exit
  然后回到这里执行：$0 collect
EOF
}

do_clean() {
    need debugfs
    local cmds=""
    for j in "${PHASES[@]}" "${DAILY_PHASES[@]}"; do
        cmds+="
rm $GUEST_DIR/out-$j.json"
    done
    for f in "${TEST_FILES[@]}"; do
        cmds+="
rm $GUEST_DIR/$f"
    done
    for f in "${DAILY_FILES[@]}"; do
        cmds+="
rm $DAILY_DIR/$f"
    done
    dbw "$cmds" >/dev/null
    echo "[guest] 已清理上一次的输出和测试文件" >&2
}

do_collect() {
    need debugfs
    mkdir -p "$RESULTS"
    local got=0
    for j in "${PHASES[@]}"; do
        if debugfs -R "dump $GUEST_DIR/out-$j.json $RESULTS/guest-$j.json" "$IMG" 2>/dev/null \
           && [ -s "$RESULTS/guest-$j.json" ]; then
            echo "[guest] 取回 out-$j.json ($(stat -c %s "$RESULTS/guest-$j.json") 字节)" >&2
            got=$((got + 1))
        else
            rm -f "$RESULTS/guest-$j.json"
            echo "[guest] 没有 out-$j.json（这一步还没在 guest 里跑过？）" >&2
        fi
    done
    [ "$got" -gt 0 ] || { echo "[guest] 没有任何结果可解析" >&2; exit 1; }

    # 只喂 PHASES 明确列出的文件，不用 guest-*.json 通配：daily 阶段取回的
    # guest-dailyprep.json / guest-dailyv2.json 也在 results 目录里，通配会
    # 把不同口径的行混进这张表。
    python3 "$HERE/parse-fio.py" xkernel-kext4 \
        "${PHASES[@]/#/$RESULTS/guest-}.json" \
        > "$RESULTS/guest-fio.csv"
    echo "[guest] -> $RESULTS/guest-fio.csv" >&2
    column -s, -t "$RESULTS/guest-fio.csv"
}

do_collect_daily() {
    need debugfs
    mkdir -p "$RESULTS"
    local got=0
    for j in "${DAILY_PHASES[@]}"; do
        if debugfs -R "dump $GUEST_DIR/out-$j.json $RESULTS/guest-$j.json" "$IMG" 2>/dev/null \
           && [ -s "$RESULTS/guest-$j.json" ]; then
            echo "[guest] 取回 out-$j.json ($(stat -c %s "$RESULTS/guest-$j.json") 字节)" >&2
            got=$((got + 1))
        else
            rm -f "$RESULTS/guest-$j.json"
            echo "[guest] 没有 out-$j.json（guest 里跑过 $j 吗？）" >&2
        fi
    done
    [ "$got" -gt 0 ] || { echo "[guest] 没有任何 daily 结果可解析" >&2; exit 1; }

    # 只喂本轮明确列出的文件，不用通配，避免把别的 guest-*.json 吞进来。
    python3 "$HERE/parse-fio.py" xkernel-kext4-daily \
        "${DAILY_PHASES[@]/#/$RESULTS/guest-}.json" \
        > "$RESULTS/guest-fio-daily.csv"
    echo "[guest] -> $RESULTS/guest-fio-daily.csv" >&2
    column -s, -t "$RESULTS/guest-fio-daily.csv"
}

do_collect_nftb() {
    need debugfs
    mkdir -p "$RESULTS"
    if debugfs -R "dump $GUEST_DIR/out-nftb.json $RESULTS/guest-nftb.json" "$IMG" 2>/dev/null \
       && [ -s "$RESULTS/guest-nftb.json" ]; then
        echo "[guest] 取回 out-nftb.json ($(stat -c %s "$RESULTS/guest-nftb.json") 字节)" >&2
    else
        rm -f "$RESULTS/guest-nftb.json"
        echo "[guest] 没有 out-nftb.json（guest 里跑过 nftb 吗？）" >&2
        exit 1
    fi
    # 独立 CSV：nftb 是 time_based 稳态口径，不能混进主表或 serial 表。
    python3 "$HERE/parse-fio.py" xkernel-kext4-nftb "$RESULTS/guest-nftb.json" \
        > "$RESULTS/guest-fio-nftb.csv"
    echo "[guest] -> $RESULTS/guest-fio-nftb.csv" >&2
    column -s, -t "$RESULTS/guest-fio-nftb.csv"
}

case "${1:-}" in
    inject) do_inject ;;
    clean)  do_clean ;;
    collect) do_collect ;;
    collect-daily) do_collect_daily ;;
    collect-nftb) do_collect_nftb ;;
    *) echo "用法: $0 {inject|clean|collect|collect-daily|collect-nftb}" >&2; exit 2 ;;
esac
