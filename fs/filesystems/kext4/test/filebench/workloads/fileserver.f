# fileserver.f —— 文件服务器负载（kext4 适配版，改自上游 workloads/fileserver.f）。
#
# 相对上游的改动及理由：
#   $dir        /tmp -> /root/fbtest/data（测试数据集中在注入目录，collect 好清理）
#   $nfiles     10000 -> 500、$filesize mean 128k -> 64k、$nthreads 50 -> 8
#               kext4 在 guest 实测带 fsync 顺序写仅 ~2.3 MiB/s、无 fsync 写
#               83-350 MiB/s（见 ../../results/guest-fio.csv），上游规模
#               （10000 x 128k ≈ 1.2 GiB 预分配 + 50 线程）要跑数小时，
#               缩到 ~32 MiB 文件集、8 线程，几分钟内出结果。
#   $runtime    60 -> 30（guest 单次开机时间宝贵）
# 语义保留：gamma 分布文件大小（cvar-gamma 已静态链入二进制）、prealloc=80、
#   create/write/append/read/delete/stat 全操作链。

set $dir=/root/fbtest/data
set $nfiles=500
set $meandirwidth=20
set $filesize=cvar(type=cvar-gamma,parameters=mean:65536;gamma:1.5)
set $nthreads=8
set $iosize=1m
set $meanappendsize=16k
set $runtime=30

define fileset name=bigfileset,path=$dir,size=$filesize,entries=$nfiles,dirwidth=$meandirwidth,prealloc=80

define process name=filereader,instances=1
{
  thread name=filereaderthread,memsize=10m,instances=$nthreads
  {
    flowop createfile name=createfile1,filesetname=bigfileset,fd=1
    flowop writewholefile name=wrtfile1,srcfd=1,fd=1,iosize=$iosize
    flowop closefile name=closefile1,fd=1
    flowop openfile name=openfile1,filesetname=bigfileset,fd=1
    flowop appendfilerand name=appendfilerand1,iosize=$meanappendsize,fd=1
    flowop closefile name=closefile2,fd=1
    flowop openfile name=openfile2,filesetname=bigfileset,fd=1
    flowop readwholefile name=readfile1,fd=1,iosize=$iosize
    flowop closefile name=closefile3,fd=1
    flowop deletefile name=deletefile1,filesetname=bigfileset
    flowop statfile name=statfile1,filesetname=bigfileset
  }
}

echo  "File-server Version 3.0 personality successfully loaded"

run $runtime
