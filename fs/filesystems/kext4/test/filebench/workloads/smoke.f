# smoke.f —— 最小可行负载：先证明 filebench 能在 X-Kernel + kext4 上跑通。
#
# 只做三件事：建 1 个 1 MiB 文件（prealloc）、单线程顺序写、汇总。
# 任何一步失败（共享内存、信号量、文件 IO）都会在这里最早暴露，
# 避免直接跑大负载时浪费 guest 时间。
#
# 上游没有这个文件，是 kext4 测试套自加的。
#
# 为什么必须有 finishonbytes 封顶（第二轮真机实测出来的坑）：
#   filebench 的 write flowop 顺序写分支只在当前 offset 写一次，
#   写到文件尾不会绕回开头（对比 read flowop：ret == 0 时会
#   lseek(fd, 0, SEEK_SET) 绕回）。define file 的 size= 只用于 prealloc，
#   不是写入上界。于是文件按 ~1 GiB/s 无限增长，而 X-Kernel 的页缓存
#   只增不减（没有 LRU 回收、没有后台回写线程，脏页只在 fsync/sync/
#   unlink/unmount 时才落盘释放），guest 只有 1 GiB 内存 —— 开跑约
#   1.1 秒后内核给不出新页，缺页失败转 SIGSEGV，filebench 报
#   "Unexpected Process termination Code 11"。
#   finishonbytes 让线程在累计写满 $wrlimit 后干净退出，把内存占用钉死。
#   Linux 上不需要这一行，因为回写+回收会让内存用量恒定。
#
# 为什么还必须配 set mode quit firstdone：
#   finishonbytes 到限之后返回 FILEBENCH_NORSC，flowop.c 对这个返回值的
#   处理取决于当前 run mode：
#     - quit firstdone -> ABORT_RSRC，正常收尾并打印统计；
#     - quit alldone   -> 不设 abort，同样正常收尾；
#     - 默认的 timeout -> 打 "WARNING! Run stopped early: flowop ...
#       could not obtain a file" 并置 ABORT_ERROR，stats_snap() 随即
#       "NO VALID RESULTS!" 直接 return，一行统计都没有。
#   第三轮真机就是踩了这个：64 MiB 在 0.12 秒内写完（~530 MB/s，纯页缓存
#   速度），封顶逻辑本身完全正确，但 timeout 模式把"正常到限"当成了错误。
#   那句 "could not obtain a file" 是 NORSC 的通用文案，跟文件无关，别去查。
#
# 副作用：真正写数据只花了 0.12 秒，但 parser_pause() 是 sleep(1) 轮询
# shm_f_abort 的，主进程要等满 1 秒才发现线程已经收工，统计窗口因此被拉成
# 整 1 秒。第四轮报出的 64.1 mb/s = 64 MiB / 1 s，比真实速率（~530 mb/s）
# 低了约 8 倍。所以 IO Summary 的 ops/s 不要当性能数字读，smoke 的判据只有
# 一条——有没有产出 IO Summary。

set $dir=/root/fbtest/data
set $filesize=1m
set $iosize=64k
set $nthreads=1
# 64 MiB 只占实测可用页缓存预算（~650 MiB）的 10%，留足余量；
# 冒烟只关心"跑没跑通"，不关心统计窗口长短。
set $wrlimit=64m

# finishonbytes 到限时靠这个模式干净收尾（见文件头注释）
set mode quit firstdone

define file name=smokefile,path=$dir,size=$filesize,prealloc

define process name=writer,instances=1
{
  thread name=writerthread,memsize=1m,instances=$nthreads
  {
    flowop write name=smokewrite,filename=smokefile,iosize=$iosize
    flowop finishonbytes name=finish,value=$wrlimit
  }
}

echo  "Smoke personality successfully loaded"

run 3
