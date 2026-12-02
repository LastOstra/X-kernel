# randomwrite.f —— 随机写（kext4 适配版，改自上游）。
#
# 改动：
#   $dir        /tmp -> /root/fbtest/data
#   $filesize   5g -> 32m（预分配时间可控，32 MiB 也足够容纳 8k 随机写的
#               地址空间，避免缓存全命中又不至于跑不完）
#   $directio   保留 =0（不用 O_DIRECT，kext4 未验证）
#   补 run      上游缺 run 语句。

set $dir=/root/fbtest/data
set $filesize=32m
set $iosize=8k
set $nthreads=1
set $workingset=0
set $directio=0

define file name=largefile1,path=$dir,size=$filesize,prealloc,reuse,paralloc

define process name=rand-write,instances=1
{
  thread name=rand-thread,memsize=5m,instances=$nthreads
  {
    flowop write name=rand-write1,filename=largefile1,iosize=$iosize,random,workingset=$workingset,directio=$directio
  }
}

echo "Random Write Version 3.0 personality successfully loaded"

run 30
