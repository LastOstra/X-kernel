# varmail.f —— 邮件服务器负载（kext4 适配版，改自上游 workloads/varmail.f）。
#
# 这是 filebench 里 fsync 最密集的负载：每轮迭代 2 次 append + 2 次 fsync。
# kext4 实测带 fsync 顺序写仅 ~2.3 MiB/s（../../results/guest-fio.csv），
# 所以规模必须小：
#   $nfiles     1000 -> 200、$nthreads 16 -> 4（预分配 ~3 MiB，秒级完成）
#   run         60 -> 30
#   $dir        /tmp -> /root/fbtest/data
# 语义保留：gamma 分布文件大小、delete/create/append/fsync/read 全链路，
#   fsync 频率不动（这正是本负载的测量点）。

set $dir=/root/fbtest/data
set $nfiles=200
set $meandirwidth=1000000
set $filesize=cvar(type=cvar-gamma,parameters=mean:16384;gamma:1.5)
set $nthreads=4
set $iosize=1m
set $meanappendsize=16k

define fileset name=bigfileset,path=$dir,size=$filesize,entries=$nfiles,dirwidth=$meandirwidth,prealloc=80

define process name=filereader,instances=1
{
  thread name=filereaderthread,memsize=10m,instances=$nthreads
  {
    flowop deletefile name=deletefile1,filesetname=bigfileset
    flowop createfile name=createfile2,filesetname=bigfileset,fd=1
    flowop appendfilerand name=appendfilerand2,iosize=$meanappendsize,fd=1
    flowop fsync name=fsyncfile2,fd=1
    flowop closefile name=closefile2,fd=1
    flowop openfile name=openfile3,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile3,fd=1,iosize=$iosize
    flowop appendfilerand name=appendfilerand3,iosize=$meanappendsize,fd=1
    flowop fsync name=fsyncfile3,fd=1
    flowop closefile name=closefile3,fd=1
    flowop openfile name=openfile4,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile4,fd=1,iosize=$iosize
    flowop closefile name=closefile4,fd=1
  }
}

echo  "Varmail Version 3.0 personality successfully loaded"

run 30
