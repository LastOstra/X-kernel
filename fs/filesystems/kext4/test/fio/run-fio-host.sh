#!/usr/bin/env bash
# run-fio-host.sh —— 在宿主真实 Linux 上跑同一份 fio job，作为“硬件/真内核”基线。
#
# 作用：回答“到底是测试程序有问题，还是 KExt4 就这么慢”。
#   宿主这份数字 = 真实 Linux ext4 + 同一块 NVMe + 同样的 job（psync / buffered）。
#   guest 那份数字 = X-Kernel KExt4 + virtio-blk + 同一块宿主 NVMe。
#   两者之差才是 KExt4 与成熟实现的真实差距；如果 guest 和宿主同量级，
#   说明之前 bench 里 0.4 MiB/s 那种数字是合成测试自身的问题。
#
# 注意 job 里的 filename 是绝对路径 /root/fiotest/...，fio 对绝对 filename 不会
# 应用 --directory，所以这里用 sed 生成宿主路径的副本，而不是直接复用原文件。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
FIO="${FIO:-/tmp/fioget/fio-fio-3.36/fio}"
# 基线目录必须和 disk.img 落在同一个文件系统上，才是同一块物理盘的对比。
# fio dir -> test -> kext4 -> filesystems -> fs -> repo，所以是 5 层。
BASE_DIR="${BASE_DIR:-$HERE/../../../../../host-fio-baseline}"
RESULTS="$(cd "$HERE/.." && pwd)/results"

BASE_DIR="$(realpath -m "$BASE_DIR")"
mkdir -p "$BASE_DIR" "$RESULTS"

echo "[host] fio     = $FIO" >&2
echo "[host] 基线目录 = $BASE_DIR" >&2
echo "[host] 文件系统 = $(stat -f -c %T "$BASE_DIR")  设备 = $(df -h "$BASE_DIR" | tail -1)" >&2
[ -x "$FIO" ] || { echo "[host] 找不到可执行的 fio：$FIO" >&2; exit 1; }

gen_jobs() {
    local src="$1" dst="$2"
    sed "s#/root/fiotest#$BASE_DIR#g" "$src" > "$dst"
}

run_phase() {
    local name="$1" job="$2"
    local tmp; tmp="$(mktemp -d)"
    gen_jobs "$HERE/$job" "$tmp/$job"
    echo "[host] ===== $name ($job) =====" >&2
    # 用 JSON 而不是 terse：terse v3 的字段位置在 size 较小、作业毫秒级结束时
    # 不可靠（吞吐字段会落在 46+ 位置），guest 内也没有 python 可解析，
    # 所以统一由宿主 python3（parse-fio.py）解析 JSON。
    "$FIO" --output-format=json --output="$RESULTS/host-$name.json" \
        "$tmp/$job" > "$RESULTS/host-$name.log" 2>&1 || true
    rm -rf "$tmp"
    echo "[host] $name 完成 -> $RESULTS/host-$name.json" >&2
}

drop_host_cache() {
    # 宿主这边理论上可以 echo 3 > /proc/sys/vm/drop_caches 做冷缓存读，
    # 但 guest 里没有等价原语，所以为了口径一致，读侧默认保持 buffered + 热缓存，
    # 只有在以 root 运行、能真正丢缓存时才做，并在名字里标出来。
    if [ -w /proc/sys/vm/drop_caches ] && id -u >/dev/null 2>&1 && [ "$(id -u)" = "0" ]; then
        sync
        echo 3 > /proc/sys/vm/drop_caches
        DROP_MARK="cold"
        echo "[host] 已丢页缓存，读侧为冷缓存" >&2
    else
        DROP_MARK="warm"
        echo "[host] 非 root，无法丢页缓存：读侧数字是页缓存命中，只能当作上界参考" >&2
    fi
}

run_phase write kext4-write.fio
run_phase prepare kext4-prepare.fio
# kext4-blkdev.fio 故意不在宿主跑：它读的是 guest 的 /dev/vda，宿主上没有
# 对应物（宿主盘是 nvme0n1p5 且挂着根文件系统），拿它做基线口径不成立。
run_phase nofsync kext4-nofsync.fio
drop_host_cache
run_phase read kext4-read.fio

python3 "$HERE/parse-fio.py" "host-nvme-ext4-$DROP_MARK" "$RESULTS"/host-*.json \
    > "$RESULTS/host-fio.csv"
column -s, -t "$RESULTS/host-fio.csv"
