#!/bin/sh
# drive.sh —— 在 X-Kernel guest 串口 shell 里驱动 filebench。
#
# 用法：
#   sh /root/fbtest/drive.sh            # 按默认顺序跑全部 workload
#   sh /root/fbtest/drive.sh smoke      # 只跑冒烟
#   sh /root/fbtest/drive.sh fileserver varmail   # 跑指定的几个
#
# 每个 workload 的完整输出写到 /root/fbtest/out-<名字>.log（关机 sync 落盘，
# 宿主用 run-filebench-guest.sh collect 取回），同时打到串口方便肉眼盯进度。
# 标记行 FB_START / FB_DONE / FB_END 给宿主侧对齐串口记录用。
#
# 只用 POSIX sh 语法：guest 里没有 bash。

BASE=/root/fbtest
DATA=$BASE/data
FB=$BASE/filebench

# 默认顺序：先冒烟确认环境可用，再跑真实负载。
# 单个 workload 出错不中止后面的（rc 记进 out 日志，collect 时能看出来）。
PHASES="smoke fileserver varmail webserver singlestreamwrite singlestreamread randomwrite randomread createfiles"
[ $# -gt 0 ] && PHASES="$*"

echo "FB_START $PHASES"

[ -x "$FB" ] || { echo "FB_END missing-binary"; exit 1; }
mkdir -p "$DATA"

for w in $PHASES; do
	[ -f "$BASE/$w.f" ] || { echo "FB_DONE $w rc=missing-workload"; continue; }
	echo "FB_START $w"
	# 上一个 workload 的残留文件会污染下一个的文件集布局（fileserver 和
	# varmail 的文件集同名 bigfileset），每轮开始前清空数据目录。
	# 用 cd + rm -rf * 而不是 find -delete：guest 的工具集是 busybox 级别，
	# rm -r 一定有，find 的 GNU 扩展不一定有。
	(cd "$DATA" && rm -rf *) 2>/dev/null
	"$FB" -f "$BASE/$w.f" > "$BASE/out-$w.log" 2>&1
	rc=$?
	# 不能信 rc：filebench 子进程被信号打死、打印 "NO VALID RESULTS!" 之后
	# 退出码依然是 0。唯一可靠的成功判据是产出了 IO Summary。
	if grep -q 'IO Summary' "$BASE/out-$w.log"; then
		status=OK
	else
		status=NO_RESULT
		[ "$rc" -eq 0 ] && rc=1
	fi
	# 串口上也打一份尾部摘要，跑没跑完不用等 collect 就能知道。
	# tail 不存在也无所谓，完整输出已落盘。
	command -v tail >/dev/null 2>&1 && tail -n 25 "$BASE/out-$w.log"
	echo "FB_DONE $w rc=$rc $status"
done

sync
echo "FB_END"
