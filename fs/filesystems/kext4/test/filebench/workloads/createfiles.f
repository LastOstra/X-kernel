# createfiles.f —— 文件创建吞吐（kext4 适配版，改自上游）。
#
# 改动：
#   $dir        /tmp -> /root/fbtest/data
#   $nfiles     50000 -> 2000、$nthreads 16 -> 4
#               元数据操作（create+write+close）在 kext4 上速度未知，
#               2000 个 16k 文件（~32 MiB）足够出 ops/s 统计又不至于把
#               guest 跑挂；mode quit firstdone 语义保留：任一实例完成
#               自己的份额即整体退出，不需要 run 时长兜底，但加上无害。
#   $meandirwidth 100 -> 50（2000 文件分 40 个目录，接近真实布局）

set $dir=/root/fbtest/data
set $nfiles=2000
set $meandirwidth=50
set $meanfilesize=16k
set $iosize=1m
set $nthreads=4

set mode quit firstdone

define fileset name=bigfileset,path=$dir,size=$meanfilesize,entries=$nfiles,dirwidth=$meandirwidth

define process name=filecreate,instances=1
{
  thread name=filecreatethread,memsize=10m,instances=$nthreads
  {
    flowop createfile name=createfile1,filesetname=bigfileset,fd=1
    flowop writewholefile name=writefile1,fd=1,iosize=$iosize
    flowop closefile name=closefile1,fd=1
  }
}

echo  "Createfiles Version 3.0 personality successfully loaded"

run 60
