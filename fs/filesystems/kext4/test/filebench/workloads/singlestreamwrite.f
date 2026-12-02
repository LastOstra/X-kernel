# singlestreamwrite.f —— 单流顺序写（kext4 适配版，改自上游 workloads/singlestreamwrite.f）。
#
# 改动：
#   $dir    /tmp -> /root/fbtest/data
#   结构    上游是 "define file + flowop write"，这里改成
#           "createfile + writewholefile + closefile + deletefile" 循环。
#           原因见下面「为什么不能照抄上游」。
#   文件大小  32m：单轮循环的常驻页缓存上界就是它。
#   补 run  上游 singlestreamwrite.f 根本没有 run 语句（只会加载 personality
#           然后退出），这里必须补上才真正测量。
# 无 fsync、无 directio（kext4 的 O_DIRECT 支持未验证，fio 套也没测过）。
#
# ── 为什么不能照抄上游 ──────────────────────────────────────────────
# 上游形态是 `define file size=$filesize,prealloc,reuse` + `flowop write`，
# 靠 write flowop 在 runtime 内反复重写同一个文件。这个假设是错的：
#   * flowoplib_write() 的顺序分支只在当前 offset 调一次 write()，
#     写到文件尾**不绕回开头**；
#   * 对比 flowoplib_read()：读到 EOF（ret == 0）会 lseek(fd, 0, SEEK_SET)
#     绕回。这就是 singlestreamread 能跑完、singlestreamwrite 必死的根源；
#   * flowoplib_filesetup() 只 open 一次 fd 并跨迭代复用，offset 单调前进；
#   * `size=` 只决定 prealloc 的大小，不是写入上界；`reuse` 只是"别删了重建"，
#     跟绕回没有任何关系。
# 所以文件会以 ~1 GiB/s 无限增长。在 Linux 上这没问题——后台回写把脏页刷盘、
# 回收把干净页释放，内存用量恒定。但 X-Kernel 的页缓存目前只增不减
# （没有 LRU 回收/shrinker，没有 flusher 后台线程，脏页只由
# fsync/fdatasync/msync/sync/syncfs/unmount/init 退出同步驱动），
# 内存不够时也不会"先回收再重试"，缺页直接失败并给用户态 SIGSEGV。
# 真机实测：guest 1 GiB 内存，开跑后 1.01 秒即
# "Unexpected Process termination Code 11"。
#
# 本文件的替代方案是"反复整体重写一个 32 MiB 文件"：createfile 出来的新文件
# offset 为 0，writewholefile 正好顺序写满 wss 就停，deletefile 释放页缓存，
# 于是内存占用被钉在 ~32 MiB，30 秒能跑满。代价是 IO Summary 的 ops/s
# 里混进了 create/close/delete 三个元数据操作，看吞吐请以
# Per-Operation Breakdown 里 wrtfile1 的 mb/s 为准。
# 真正的"无界单流顺序写"要等内核补上页缓存回收 + 后台回写才能照抄上游。

set $dir=/root/fbtest/data
set $filesize=32m
set $iosize=1m
set $nthreads=1
set $runtime=30

# 不加 prealloc：文件全部由循环里的 createfile 现场建，
# 保证每次 writewholefile 都从 offset 0 开始。
define fileset name=seqfile,path=$dir,size=$filesize,entries=1,dirwidth=20

define process name=seqwrite,instances=1
{
  thread name=seqwrite,memsize=10m,instances=$nthreads
  {
    flowop createfile name=createfile1,filesetname=seqfile,fd=1
    flowop writewholefile name=wrtfile1,srcfd=1,fd=1,iosize=$iosize
    flowop closefile name=closefile1,fd=1
    flowop deletefile name=deletefile1,filesetname=seqfile
  }
}

echo  "Single Stream Write Version 3.0 personality successfully loaded"

run $runtime
