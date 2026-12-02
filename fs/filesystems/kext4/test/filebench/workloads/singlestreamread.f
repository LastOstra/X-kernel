# singlestreamread.f —— 单流顺序读（kext4 适配版，改自上游）。
#
# 改动：
#   $dir        /tmp -> /root/fbtest/data
#   $filesize   5g -> 32m（kext4 读实测 13-61 MiB/s，5 GiB 预分配要按小时计；
#               32 MiB 预分配秒级完成，30 秒内可完整扫多遍）
#   补 run      与 singlestreamwrite 同理，上游缺 run 语句。

set $dir=/root/fbtest/data
set $filesize=32m
set $nthreads=1
set $iosize=1m

define file name=largefile1,path=$dir,size=$filesize,prealloc,reuse

define process name=seqread,instances=1
{
  thread name=seqread,memsize=10m,instances=$nthreads
  {
    flowop read name=seqread,filename=largefile1,iosize=$iosize
  }
}

echo  "Single Stream Read Version 3.0 personality successfully loaded"

run 30
