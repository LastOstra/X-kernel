#!/bin/sh
# drive-linux.sh —— 在 Linux guest 里驱动 filebench，作为 X-Kernel 侧的对照组。
#
# 这是 drive.sh 的 Linux 版。两者刻意保持一致的地方：
#   - 同一个 filebench 静态二进制（aarch64 / statically linked，两边共用一份文件，
#     工具版本不是变量）；
#   - 同一批 .f 文件，由 run-filebench-linux.py 直接从 test/filebench/workloads/
#     注入，不复制、不改写，所以两边跑的是字节级相同的 workload 定义；
#   - 同样的执行顺序，同样每轮清空数据目录（fileserver 和 varmail 的文件集同名
#     bigfileset，残留会污染下一轮的文件集布局）；
#   - 同样以日志里有没有 "IO Summary" 判定成功，不信退出码。
#
# 唯一差异：完整输出 cat 到串口。Linux 侧由 run-filebench-linux.py 从 serial.log
# 回收结果，rootfs 副本跑完即删，不依赖关机后再 debugfs dump。
#
# 只用 POSIX sh 语法：guest 里是 busybox。

BASE=/root/fbtest
DATA=$BASE/data
FB=$BASE/filebench
WL=$BASE/workloads

# 顺序与 drive.sh 完全一致，便于逐行对齐两份结果。
PHASES="smoke fileserver varmail webserver singlestreamwrite singlestreamread randomwrite randomread createfiles"
[ $# -gt 0 ] && PHASES="$*"

echo "FB_START $PHASES"

[ -x "$FB" ] || { echo "FB_END missing-binary"; exit 1; }
mkdir -p "$DATA"

# 记录环境，事后核对两边是否真的可比（内存、CPU 数、内核版本、挂载参数）。
echo "FB_ENV kernel=$(uname -r)"
echo "FB_ENV mem=$(grep MemTotal /proc/meminfo 2>/dev/null)"
echo "FB_ENV smp=$(grep -c ^processor /proc/cpuinfo 2>/dev/null)"
echo "FB_ENV mount=$(grep " $DATA " /proc/mounts 2>/dev/null || grep ' / ' /proc/mounts 2>/dev/null)"

for w in $PHASES; do
	if [ ! -f "$WL/$w.f" ]; then
		echo "FB_DONE $w rc=missing-workload"
		continue
	fi
	echo "FB_START $w"
	(cd "$DATA" && rm -rf *) 2>/dev/null
	"$FB" -f "$WL/$w.f" > "$BASE/out-$w.log" 2>&1
	rc=$?
	if grep -q 'IO Summary' "$BASE/out-$w.log"; then
		status=OK
	else
		status=NO_RESULT
		[ "$rc" -eq 0 ] && rc=1
	fi
	# 完整输出上串口，宿主侧才能从 serial.log 直接解析。
	cat "$BASE/out-$w.log"
	echo "FB_DONE $w rc=$rc $status"
done

sync
echo "FB_END"
