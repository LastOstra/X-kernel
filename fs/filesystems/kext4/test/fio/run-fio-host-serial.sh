#!/usr/bin/env bash
# run-fio-host-serial.sh —— 宿主 Linux ext4 上的「串行版 / 单作业版 / 串行 nofsync」对照。
#
# 这是 run-fio-host.sh 的姊妹脚本，只跑本轮新增的三个 job：
#   wserial   kext4-wserial.fio  5 作业 + stonewall（串行，带 fsync）
#   wsolo     kext4-wsolo.fio    1 作业（零竞争基线，带 fsync）
#   nfserial  kext4-nfserial.fio 5 作业 + stonewall（串行，无 fsync）
# 输出到新文件名 host-wserial.json / host-wsolo.json / host-nfserial.json，
# 不会覆盖并发版的原始证据 host-write.json / host-nofsync.json。
#
# 要回答的问题：guest 那边「并发 5 作业」比「串行 5 作业」慢 20 倍、write 长尾
# 621ms，到底是 fio 口径被并发污染，还是 KExt4 挂载级读写锁的真实代价。
# 判定方法就是看真 Linux ext4 在同一份 job 上并发与串行的差距：
#   宿主并发 ≈ 宿主串行  →  Linux 没有这种惩罚，guest 的 20 倍差是 KExt4 自己的锁；
#   宿主并发 ≪ 宿主串行  →  并发惩罚是 ext4 共性，guest 只是被放大。
#
# 注意：run-fio-host.sh 最后用 host-*.json 通配符重算 host-fio.csv，
# 本脚本产出的新文件会被那个通配符一起吃进去。所以本脚本的 CSV 单独写成
# host-fio-serial.csv，且不去动 host-fio.csv。
#
# 沙箱里没有 root，无法 echo 3 > /proc/sys/vm/drop_caches，所以这份数字是
# 热页缓存口径；写侧作业本来就 direct=0 + buffered，与 guest 侧口径一致。
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
FIO="${FIO:-/tmp/fioget/fio-fio-3.36/fio}"
# 基线目录必须和 disk.img 落在同一个文件系统上，才是同一块物理盘的对比。
BASE_DIR="${BASE_DIR:-$HERE/../../../../../host-fio-baseline}"
RESULTS="$(cd "$HERE/.." && pwd)/results"

BASE_DIR="$(realpath -m "$BASE_DIR")"
mkdir -p "$BASE_DIR" "$RESULTS"

# 本轮的 phase 名 -> job 文件；顺序即执行顺序。
PHASES=(wserial wsolo nfserial)
JOBS=(kext4-wserial.fio kext4-wsolo.fio kext4-nfserial.fio)

[ -x "$FIO" ] || {
    echo "[host-serial] 找不到可执行的 fio：$FIO" >&2
    echo "[host-serial] 宿主没有 root，不能 apt 安装，需从源码编译到上面这个路径。" >&2
    exit 1
}

# 并发版的原始证据（host-write.json / host-nofsync.json 等）本脚本从不写入；
# 本轮自己的产物重跑则要先清掉，避免上一轮的旧 JSON 混进 CSV。
if [ "${FORCE:-0}" != "1" ]; then
    for name in "${PHASES[@]}"; do
        [ -e "$RESULTS/host-$name.json" ] && {
            echo "[host-serial] $RESULTS/host-$name.json 已存在，加 FORCE=1 才会覆盖" >&2
            exit 1
        }
    done
fi

echo "[host-serial] fio      = $FIO ($("$FIO" --version))" >&2
echo "[host-serial] 基线目录 = $BASE_DIR" >&2
echo "[host-serial] 文件系统 = $(stat -f -c %T "$BASE_DIR")  设备 = $(df -h "$BASE_DIR" | tail -1)" >&2
echo "[host-serial] 内核     = $(uname -r)" >&2

run_phase() {
    local name="$1" job="$2"
    local tmp; tmp="$(mktemp -d)"
    # job 里的 filename 是绝对路径 /root/fiotest/...，fio 对绝对 filename 不应用
    # --directory，所以用 sed 生成宿主路径的副本，不改动仓库里的原文件。
    sed "s#/root/fiotest#$BASE_DIR#g" "$HERE/$job" > "$tmp/$job"
    echo "[host-serial] ===== $name ($job) =====" >&2
    "$FIO" --output-format=json --output="$RESULTS/host-$name.json" \
        "$tmp/$job" > "$RESULTS/host-$name.log" 2>&1 || true
    rm -rf "$tmp"
    [ -s "$RESULTS/host-$name.json" ] || {
        echo "[host-serial] $name 没有产出 JSON，见 $RESULTS/host-$name.log" >&2
        exit 1
    }
    echo "[host-serial] $name 完成 -> $RESULTS/host-$name.json" >&2
}

for i in "${!PHASES[@]}"; do
    run_phase "${PHASES[$i]}" "${JOBS[$i]}"
done

# 清掉本轮的基线数据文件。unlink=1 正常会自己删，这里是兜底：
# 宿主基线目录和 disk.img 在同一个文件系统上，残留会占掉对比盘的空间。
for f in ws4k ws16k ws64k ws128k wsrw4k solo4k nfs4k nfs16k nfs64k nfs128k nfsrw4k; do
    rm -f "$BASE_DIR/$f"
done

python3 "$HERE/parse-fio.py" host-nvme-ext4-serial \
    "$RESULTS"/host-wserial.json "$RESULTS"/host-wsolo.json "$RESULTS"/host-nfserial.json \
    > "$RESULTS/host-fio-serial.csv"
echo "[host-serial] 吞吐 -> $RESULTS/host-fio-serial.csv" >&2

# 对照表：同一份 job 在「宿主并发 / 宿主串行 / guest 并发 / guest 串行」下的
# 吞吐与延迟。guest 串行列用 wserial2（Run A，挂载后首个 workload，无偶发抖动）。
python3 - "$RESULTS" <<'PY'
import json, os, sys

results = sys.argv[1]
# (列标题, 文件名, 是否缺失时静默)
columns = [
    ("宿主并发", "host-write.json"),
    ("宿主串行", "host-wserial.json"),
    ("宿主单作业", "host-wsolo.json"),
    ("guest并发", "guest-write.json"),
    ("guest串行", "guest-wserial2.json"),
    ("guest单作业", "guest-wsolo.json"),
]

def load(name):
    path = os.path.join(results, name)
    if not os.path.exists(path):
        return {}
    doc = json.load(open(path, encoding="utf-8"))
    out = {}
    for job in doc.get("jobs", []):
        out[job["jobname"]] = job
    return out

tables = {label: load(name) for label, name in columns}

def mib_s(job, rw="write"):
    bw = (job.get(rw) or {}).get("bw", 0)
    return bw / 1024.0 if bw else 0.0

def ms(v):
    return "-" if not v else f"{v / 1e6:.2f}"

# 作业名在各文件里是一致的（wsolo 只有一个自己的名字），按出现顺序取并集。
names = []
for label, _ in columns:
    for n in tables[label]:
        if n not in names:
            names.append(n)

print()
print("吞吐 (MiB/s，write 方向)")
hdr = f"{'作业':<20}" + "".join(f"{label:>12}" for label, _ in columns)
print(hdr)
print("-" * len(hdr))
for n in names:
    row = f"{n:<20}"
    for label, _ in columns:
        job = tables[label].get(n)
        row += f"{(f'{mib_s(job):.2f}' if job else '-'):>12}"
    print(row)

print()
print("write 延迟 (ms)：p50 / max")
hdr = f"{'作业':<20}" + "".join(f"{label:>18}" for label, _ in columns)
print(hdr)
print("-" * len(hdr))
for n in names:
    row = f"{n:<20}"
    for label, _ in columns:
        job = tables[label].get(n)
        if not job:
            row += f"{'-':>18}"
            continue
        c = (job.get("write") or {}).get("clat_ns") or {}
        p50 = (c.get("percentile") or {}).get("50.000000", 0)
        row += f"{(ms(p50) + ' / ' + ms(c.get('max'))):>18}"
    print(row)

print()
print("fsync 延迟 (ms)：p50 / max / 次数")
hdr = f"{'作业':<20}" + "".join(f"{label:>22}" for label, _ in columns)
print(hdr)
print("-" * len(hdr))
for n in names:
    row = f"{n:<20}"
    for label, _ in columns:
        job = tables[label].get(n)
        if not job:
            row += f"{'-':>22}"
            continue
        sync = job.get("sync") or {}
        s = sync.get("lat_ns") or sync.get("total_lat_ns") or {}
        cnt = sync.get("total_ios", 0)
        if not cnt:
            row += f"{'无 fsync':>22}"
            continue
        p50 = (s.get("percentile") or {}).get("50.000000", 0)
        cell = f"{ms(p50)} / {ms(s.get('max'))} /{cnt}"
        row += f"{cell:>22}"
    print(row)
PY

# 无 fsync 家族单独一张表：作业名带 -nf 后缀，和上表不是一个作业集合，
# 混在一起只会得到一堆 “-”。这一族隔离的是「纯缓冲写 + write() 系统调用」，
# 用来验证并发惩罚是否只来自 fsync：guest 并发无 fsync 时 W max 仍有 14.5ms，
# 说明 writepages 的挂载写锁同样会挡住别的作业的 write()。
python3 - "$RESULTS" <<'PY'
import json, os, sys

results = sys.argv[1]
columns = [
    ("宿主并发nf", "host-nofsync.json"),
    ("宿主串行nf", "host-nfserial.json"),
    ("guest并发nf", "guest-nofsync.json"),
]

def load(name):
    path = os.path.join(results, name)
    if not os.path.exists(path):
        return {}
    doc = json.load(open(path, encoding="utf-8"))
    return {job["jobname"]: job for job in doc.get("jobs", [])}

tables = {label: load(name) for label, name in columns}
names = []
for label, _ in columns:
    for n in tables[label]:
        if n not in names:
            names.append(n)

def ms(v):
    return "-" if not v else f"{v / 1e6:.3f}"

print()
print("无 fsync 家族（fsync=0，纯缓冲写）")
hdr = (f"{'作业':<20}"
       + "".join(f"{label + ' MiB/s':>16}" for label, _ in columns)
       + "".join(f"{label + ' Wmax':>16}" for label, _ in columns))
print(hdr)
print("-" * len(hdr))
for n in names:
    row = f"{n:<20}"
    for label, _ in columns:
        job = tables[label].get(n)
        bw = ((job.get("write") or {}).get("bw", 0) / 1024.0) if job else 0.0
        row += f"{bw:>16.2f}"
    for label, _ in columns:
        job = tables[label].get(n)
        c = ((job.get("write") or {}).get("clat_ns") or {}) if job else {}
        row += f"{ms(c.get('max')):>16}"
    print(row)

print()
for label, name in columns:
    path = os.path.join(results, name)
    if not os.path.exists(path):
        print(f"{label:<12} （缺 {name}）")
        continue
    doc = json.load(open(path, encoding="utf-8"))
    jobs = doc.get("jobs", [])
    # fsync 总次数必须是 0，否则这一族隔离的就不是纯缓冲写，对照不成立。
    syncs = sum((j.get("sync") or {}).get("total_ios", 0) for j in jobs)
    runtime = sum((j.get("write") or {}).get("runtime", 0) for j in jobs)
    print(f"{label:<12} fsync总次数={syncs:<4} write侧runtime合计={runtime}ms")
PY
