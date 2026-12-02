#!/usr/bin/env bash
# run-filebench-guest.sh —— 把静态 filebench、drive.sh 和 workload 注入 disk.img，
# 并在 guest 关机后取回结果日志。架构与 ../fio/run-fio-guest.sh 一致。
#
# 子命令：
#   inject   备份 disk.img，写入 filebench / drive.sh / *.f
#   clean    删掉 guest 里上一次跑出来的 out-*.log 和数据文件（重跑前用）
#   collect  从 disk.img 里 dump 出 out-*.log 到 ../results/，并打印 IO Summary
#
# 为什么用 debugfs 而不是 mount：Trae 沙箱屏蔽了 /dev，loop 挂载不可用；
# debugfs 直接改 ext4 元数据，不需要提权、不污染宿主挂载表。
#
# 注意：inject/collect 之间不能让 guest 和宿主同时写这个镜像。
# 跑 guest 前务必确认 QEMU 已退出。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../../../.." && pwd)"
IMG="${IMG:-$REPO/disk.img}"
# build-filebench.sh 的最终产物，就在本目录（不要用 /var/tmp 之类的系统
# 临时目录：沙箱里那些是私有挂载，用户终端看不到）。
FB_BIN="${FB_BIN:-$HERE/filebench-aarch64}"
RESULTS="$HERE/../results"
GUEST_DIR="/root/fbtest"
DATA_DIR="/root/fbtest/data"

# 注入的 workload 列表（与 workloads/ 目录一一对应）。
WORKLOADS=(smoke fileserver varmail webserver
           singlestreamwrite singlestreamread
           randomwrite randomread createfiles)

need() {
    command -v "$1" >/dev/null 2>&1 || { echo "[fb] 缺少工具：$1" >&2; exit 1; }
}

dbw() { # 以读写方式执行一组 debugfs 命令（同 fio 套：临时文件而非 <(...)）
    local cf ef rc=0
    cf="$(mktemp)"
    ef="$(mktemp)"
    printf '%s\n' "$1" > "$cf"
    debugfs -w -f "$cf" "$IMG" 2>"$ef" || rc=$?
    # 命令串里的 rm 是「先删旧的再写新的」，首次注入时目标还不存在，
    # debugfs 会为每条打印 "File not found by ext2_lookup"。这是预期行为，
    # 连同版本横幅一起过滤掉，免得看起来像注入失败。
    grep -vE 'File not found by ext2_lookup|^debugfs [0-9]' "$ef" >&2 || true
    rm -f "$cf" "$ef"
    return $rc
}

do_inject() {
    need debugfs
    [ -b "$IMG" ] && { echo "[fb] $IMG 是块设备，拒绝操作" >&2; exit 1; }
    [ -f "$IMG" ] || { echo "[fb] 找不到镜像 $IMG" >&2; exit 1; }
    [ -x "$FB_BIN" ] || { echo "[fb] 找不到 filebench：$FB_BIN，先跑 ./build-filebench.sh" >&2; exit 1; }

    # 注入前先修一遍文件系统：如果上一次 guest 没有干净关机，镜像里会有
    # 未重放的 ext4 日志，guest 内核挂载时重放日志可能把 debugfs 刚写入
    # 的文件回滚掉。e2fsck -fy 先把日志吃掉、把错误修掉。
    if command -v e2fsck >/dev/null 2>&1; then
        e2fsck -fy "$IMG" >/dev/null 2>&1 || true
        echo "[fb] e2fsck 预检完成" >&2
    fi

    if [ ! -f "$IMG.bak-filebench" ]; then
        cp --sparse=always "$IMG" "$IMG.bak-filebench"
        echo "[fb] 已备份 -> $IMG.bak-filebench" >&2
    else
        echo "[fb] 备份已存在，跳过：$IMG.bak-filebench" >&2
    fi

    # debugfs 的 write 用宿主源文件名当目标名，先按 guest 里想要的名字 staging。
    # stage 也放仓库目录（build/stage），不用 /tmp —— 沙箱里 /tmp、/var/tmp
    # 都是私有挂载，用户终端看不到，出问题时无法排查。
    STAGE="$HERE/build/stage"
    rm -rf "$STAGE" && mkdir -p "$STAGE"
    cp "$FB_BIN" "$STAGE/filebench"
    cp "$HERE/drive.sh" "$STAGE/"
    for w in "${WORKLOADS[@]}"; do
        cp "$HERE/workloads/$w.f" "$STAGE/$w.f"
    done
    chmod 755 "$STAGE/filebench" "$STAGE/drive.sh"
    chmod 644 "$STAGE"/*.f

    # $DATA_DIR 在这里建好：workload 全部写死 $dir=/root/fbtest/data，
    # 目录不存在时 filebench 自己也会建，但预先建好可以少一个变量。
    local cmds="mkdir $GUEST_DIR
mkdir $DATA_DIR"
    for f in "$STAGE"/*; do
        local base; base="$(basename "$f")"
        # rm 不存在的文件报错无害（debugfs 会继续执行），见 fio 套注释。
        cmds+="
rm $GUEST_DIR/$base
write $f $GUEST_DIR/$base"
    done
    # write 沿用源文件 mode，这里显式补 regular 位 0100000，
    # 否则 0755 会把文件类型字段清掉（fio 套踩过的坑）。
    cmds+="
sif $GUEST_DIR/filebench mode 0100755
sif $GUEST_DIR/drive.sh mode 0100755"

    dbw "$cmds" >/dev/null
    echo "[fb] 注入完成，guest 内可见：" >&2
    debugfs -R "ls -l $GUEST_DIR" "$IMG" 2>/dev/null
    cat >&2 <<EOF

下一步（必须在真实终端里做，Trae 沙箱看不到 /dev/kvm）：
  cd $REPO
  cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig
  make run ACCEL=y
  # 启动完在串口 shell 里输入：
  #   sh /root/fbtest/drive.sh          # 全部 workload，或只跟名字跑指定的
  #   exit                              # init 退出会 sync 并断电
  然后回到这里执行：$0 collect
EOF
}

do_clean() {
    need debugfs
    local cmds=""
    for w in "${WORKLOADS[@]}"; do
        cmds+="
rm $GUEST_DIR/out-$w.log"
    done
    dbw "$cmds" >/dev/null
    # 数据文件（fileserver 500 个、createfiles 2000 个）不在这里清：
    # debugfs 的 rm 不支持 -r，逐个删太慢；guest 侧 drive.sh 每个 workload
    # 开跑前会自己清空 $DATA_DIR，残留数据不会影响下一轮。
    echo "[fb] 已清理上一次的输出日志（数据文件由 guest 侧 drive.sh 每轮自清）" >&2
}

do_collect() {
    need debugfs
    mkdir -p "$RESULTS"
    local got=0
    for w in "${WORKLOADS[@]}"; do
        # 先删旧文件：debugfs dump 失败时不会碰目标文件，如果 results 里
        # 有上一轮的残留，-s 判断会把旧结果误当成本轮取回的。
        rm -f "$RESULTS/guest-filebench-$w.log"
        if debugfs -R "dump $GUEST_DIR/out-$w.log $RESULTS/guest-filebench-$w.log" "$IMG" 2>/dev/null \
           && [ -s "$RESULTS/guest-filebench-$w.log" ]; then
            echo "[fb] 取回 out-$w.log ($(stat -c %s "$RESULTS/guest-filebench-$w.log") 字节)" >&2
            got=$((got + 1))
        else
            rm -f "$RESULTS/guest-filebench-$w.log"
            echo "[fb] 没有 out-$w.log（guest 里跑过 $w 吗？）" >&2
        fi
    done
    [ "$got" -gt 0 ] || { echo "[fb] 没有任何结果可收" >&2; exit 1; }

    echo
    printf '%-20s %s\n' "WORKLOAD" "IO SUMMARY"
    for w in "${WORKLOADS[@]}"; do
        local f="$RESULTS/guest-filebench-$w.log"
        [ -f "$f" ] || continue
        local line; line="$(grep 'IO Summary' "$f" | tail -1 || true)"
        printf '%-20s %s\n' "$w" "${line:-（没跑完/出错，看日志）}"
    done
    echo
    echo "[fb] 完整日志在 $RESULTS/guest-filebench-*.log" >&2
}

case "${1:-}" in
    inject)  do_inject ;;
    clean)   do_clean ;;
    collect) do_collect ;;
    *) echo "用法: $0 {inject|clean|collect}" >&2; exit 2 ;;
esac
