# webserver.f —— Web 服务器负载（kext4 适配版，改自上游 workloads/webserver.f）。
#
# 读多写少：10 次读只读文件集 + 1 次追加日志。kext4 实测读 13-61 MiB/s，
# 规模可以比 varmail 大一点，但仍要控制预分配时间：
#   $nfiles     1000 -> 200、$nthreads 100 -> 8
#   run         60 -> 8（不是嫌久，是内存预算算出来的硬上界，见下）
#   $dir        /tmp -> /root/fbtest/data
# 语义保留：gamma 分布、readonly 只读文件集（prealloc=100 全量预分配）、
#   日志 append（上游无 fsync，保持不加）。
#
# ── run 为什么被压到 8 秒 ───────────────────────────────────────────
# logfiles 只有 1 个文件、8 个线程每轮迭代往里 appendfilerand 一次，
# 而且从不删除，所以这个日志文件是**无限增长**的。上游在 Linux 上跑 60 秒
# 没事，因为后台回写会把脏页刷盘、回收会把缓存页释放，日志涨到几 GB
# 内存用量也不变。X-Kernel 目前两者都没有（无 LRU 回收/shrinker、无 flusher
# 后台线程，脏页只由 fsync/sync/unmount 同步驱动），页缓存只增不减，
# 写进去的每个字节都永久占着物理内存，直到文件被删除。
#
# 真机两轮实测把这条曲线量出来了：
#   第一轮（filebench 自身共享内存 177 MB）：Running 后 14.4 s 短写失败
#   第二轮（补丁 0004 把共享内存缩到 8 MB）：Running 后 19.5 s 被 SIGSEGV 打死
#   多腾出 169 MB → 多活 5.07 s，即日志追加速率 ≈ 33 MB/s；
#   反推可用页缓存预算 ≈ 650 MB（guest 总共 1 GiB）。
# 取 run 8：8 × 33 ≈ 264 MB，约占预算 40%，留 2.5 倍余量。
# 测量窗口是 8 − 1 = 7 秒（filebench 的 ops/s 扣掉 1 秒预热），
# 对这种每秒上万次读操作的负载足够出稳定统计。
#
# 等内核补上页缓存回收 + 后台回写之后，这里应该改回上游的 run 60。

set $dir=/root/fbtest/data
set $nfiles=200
set $meandirwidth=20
set $filesize=cvar(type=cvar-gamma,parameters=mean:16384;gamma:1.5)
set $nthreads=8
set $iosize=1m
set $meanappendsize=16k

define fileset name=bigfileset,path=$dir,size=$filesize,entries=$nfiles,dirwidth=$meandirwidth,prealloc=100,readonly
define fileset name=logfiles,path=$dir,size=$filesize,entries=1,dirwidth=$meandirwidth,prealloc

define process name=filereader,instances=1
{
  thread name=filereaderthread,memsize=10m,instances=$nthreads
  {
    flowop openfile name=openfile1,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile1,fd=1,iosize=$iosize
    flowop closefile name=closefile1,fd=1
    flowop openfile name=openfile2,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile2,fd=1,iosize=$iosize
    flowop closefile name=closefile2,fd=1
    flowop openfile name=openfile3,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile3,fd=1,iosize=$iosize
    flowop closefile name=closefile3,fd=1
    flowop openfile name=openfile4,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile4,fd=1,iosize=$iosize
    flowop closefile name=closefile4,fd=1
    flowop openfile name=openfile5,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile5,fd=1,iosize=$iosize
    flowop closefile name=closefile5,fd=1
    flowop openfile name=openfile6,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile6,fd=1,iosize=$iosize
    flowop closefile name=closefile6,fd=1
    flowop openfile name=openfile7,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile7,fd=1,iosize=$iosize
    flowop closefile name=closefile7,fd=1
    flowop openfile name=openfile8,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile8,fd=1,iosize=$iosize
    flowop closefile name=closefile8,fd=1
    flowop openfile name=openfile9,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile9,fd=1,iosize=$iosize
    flowop closefile name=closefile9,fd=1
    flowop openfile name=openfile10,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile10,fd=1,iosize=$iosize
    flowop closefile name=closefile10,fd=1
    flowop appendfilerand name=appendlog,filesetname=logfiles,iosize=$meanappendsize,fd=2
  }
}

echo  "Web-server Version 3.1 personality successfully loaded"

run 8
