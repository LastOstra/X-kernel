# KExt4 fio 端到端性能测试 —— X-Kernel（QEMU guest）vs 宿主 Linux ext4 基线

## 1. 测试目标

用 fio 在真实 rootfs 上端到端测 X-Kernel + KExt4 的读写性能，并拿宿主直测的
真 Linux ext4 做基线，回答：

> **KExt4 的慢，是测试方法的问题，还是它本身就这么慢？慢在哪一层？**

被测链路是完整的一条，不跳过任何环节：

```
fio → write()/read() syscall → VFS → 文件系统 → 页缓存 → 块层 → 设备
```

- **guest 侧（被测对象）**：X-Kernel + KExt4 + virtio-blk + `disk.img`
  （QEMU/KVM，aarch64，4 vCPU，1 GiB）
- **宿主侧（基线）**：真 Linux ext4 + 宿主 NVMe + **同一份 `.fio` 作业文件**

## 2. 作业文件（`.fio`）

所有作业文件的 `[global]` 段完全一致：`ioengine=psync direct=0 thread=1
numjobs=1 size=8m`。差异只在读写模式和 fsync 策略。

| 文件 | 类别 | 作用 |
|---|---|---|
| `kext4-blkdev.fio` | 裸块设备读 | `readonly=1` 直接读 `/dev/vda`，**绕过文件系统**，用来定位瓶颈在不在块层 |
| `kext4-read.fio` | 读侧 | `allow_file_create=0`，必须**新一次开机**才有冷缓存 |
| `kext4-write.fio` | 刷盘写 | 5 个作业，`end_fsync=1` + 周期 `fsync=N`。**并发跑** |
| `kext4-nofsync.fio` | 不刷盘写 | 同上但 `fsync=0`，用来拆「每次 write 开销」与「单次 fsync 净代价」 |
| `kext4-prepare.fio` | prepare | `bs=1m fsync=8`，只造读测试用的文件，**不计时** |
| `kext4-wserial.fio` | 串行刷盘写 | 每节加 `stonewall`，filename 前缀 `ws*` |
| `kext4-wsolo.fio` | 单作业基线 | 只有 `seqwrite-4k` 一节，零竞争锚点 |
| `kext4-nfserial.fio` | 串行不刷盘写 | 每节加 `stonewall`，前缀 `nfs*` |
| `kext4-dailyprep.fio` | daily-v2 造文件 | 造 `data.single` / `data.concurrent`（各 32 MiB），参数与星驿 `ext4-daily-prepare.fio` 逐字节一致 |
| `kext4-dailyv2.fio` | daily-v2 主测（暖缓存） | 10 个作业，`pre_read=1` + `time_based=1 runtime=30`，逐字节移植自星驿 `starry-test-harness/tests/fio/jobs/ext4-daily-v2.fio`，跑法见 §6.E |

## 3. 脚本

| 脚本 | 跑在哪 | 作用 |
|---|---|---|
| `run-fio-guest.sh` | 宿主 | `inject` / `clean` / `collect` / `collect-daily`：用 debugfs 把 fio 与作业注入 `disk.img`，跑完 dump 回 JSON 并压 CSV。`collect-daily` 只处理 daily-v2 产物，写独立的 `guest-fio-daily.csv` |
| `run-fio-host.sh` | 宿主 | 跑并发版基线（write / prepare / nofsync / read），产出 `host-fio.csv` |
| `run-fio-serial.sh` | 宿主 | 串行版的 `inject` / `clean` / `collect`（guest 侧） |
| `run-fio-host-serial.sh` | 宿主 | 串行版的宿主基线（wserial / wsolo / nfserial），产出 `host-fio-serial.csv` + 对照表 |
| `parse-fio.py` | 宿主 | 把 fio JSON 压成 7 字段 CSV |
| `drive.sh` | **guest 内** | 被注入到 `/root/fiotest/drive.sh`，在串口 shell 里手动执行 |

`parse-fio.py` 输出的 CSV 是 7 字段、无表头：

```
implementation,workload,block_size_bytes,size_bytes,round,elapsed_s,throughput_mib_s
```

它按 JSON 里**实际发生的**读/写方向各出一行，`block_size_bytes` 从作业节的 `bs`
取（取不到就回看 global options），`size_bytes` 支持 `4k` / `1m` 这类后缀。

## 4. 三个设计取舍

### 4.1 为什么用 debugfs 而不是 mount 来注入文件

宿主沙箱屏蔽了 `/dev`，loop 挂载不可用；`debugfs -w` 直接改 ext4 元数据，
不需要提权、不污染宿主挂载表，也不需要 guest 开机。

**代价**：操作镜像前必须确认 QEMU 已退出，否则宿主 debugfs 与 guest 同时写会
损坏文件系统（脚本里的 `check_img` 会 `pgrep qemu` 拦一道）。

另外 `debugfs` 的 `write` 命令用**源文件名**当目标名，所以注入前要先 staging 成
想要的名字；`sif ... mode` 必须带 regular 位 `0100000`（写 `0100755`），
只写 `0755` 会把文件类型字段清掉。

### 4.2 为什么 guest 侧必须手动，做不到全自动

X-Kernel 的 PID 1 是 `entry/src/init.sh`（`include_str!` 编译进内核镜像），
最后是 `exec /bin/bash -l` 掉进交互 shell；而 `xtask/xkmake/src/qemu.rs` 的
aarch64 分支**不带 `-append`**，没有 cmdline 通道可以改 `init=`。
所以只能开机后在串口里手敲命令，每次开机都要人在场。

（作为对照，真 Linux 内核有 `-append`，可以用 `init=` 把测试脚本挂成 PID 1
做到全自动。本仓库里另有一项这样的测试，见
[`../../../linux/README.md`](../../../linux/README.md)。）

### 4.3 为什么不用 `direct=1` 和 libaio/io_uring

- X-Kernel 没有 `libaio` / `io_uring` 后端，只能用 `psync`。
- X-Kernel 的 `O_DIRECT` 路径不完整，`direct=1` 会得到**静默假阳性**
  （看起来成功、数字漂亮，实际没走预期路径）。所以统一 `direct=0`（buffered）。
- 宿主基线为了口径一致也用 `psync` + `direct=0`，**放弃**了 aio/io_uring 和
  O_DIRECT 能测出的更高上限。这是有意为之：宁可数字保守，也要两边可比。

## 5. ⚠️ 串行还是并行 —— 读结果前必须先搞清楚

这是本测试最容易误读的地方，所有写侧数字的含义都取决于它。

由 `[global]` 的 `ioengine=psync / thread=1 / numjobs=1` 得到**两层语义**：

- **单个作业节内部 = 严格串行**。`numjobs=1` 只有一个线程；`psync` 是同步 IO，
  一次发一个请求，队列深度 = 1（`iodepth` 对 psync 无效，故未设置）。
- **作业节之间 = 并行**。fio 的默认行为是让一个 job 文件里所有 `[section]`
  **同时启动并发跑**，除非某节显式写 `stonewall`（等价 `wait_for_previous=yes`）。

`kext4-write.fio` / `kext4-nofsync.fio` / `kext4-read.fio` / `kext4-prepare.fio`
**都没有 `stonewall`**，所以它们的 5 个（或 4 个）作业是并发的。
`kext4-wserial.fio` / `kext4-nfserial.fio` 每节都加了 `stonewall`，是真串行；
`kext4-wsolo.fio` 只有一节，天然零竞争。

**因此 `guest-fio.csv` / `host-fio.csv` 里的写侧数字都是「5 作业并发」口径，
不是单流写速度。** 单流速度要看 `guest-fio-serial.csv` / `host-fio-serial.csv`。

### 为什么要额外做串行对照版

并发版跑出的 KExt4 吞吐远低于预期、单次 `write()` 出现数百毫秒级尾延迟，
需要判定这是 fio 口径被并发污染，还是 KExt4 的真实代价。判定方法是拿真 Linux
ext4 在**同一份 job** 上做并发 vs 串行的 A/B：

- 宿主并发 ≈ 宿主串行 → Linux 没有这种惩罚，guest 的差距是 KExt4 自己的锁；
- 宿主并发 ≪ 宿主串行 → 并发惩罚是 ext4 共性，guest 只是被放大。

判定结果与全部数据见
[`../results/ANALYSIS.md`](../results/ANALYSIS.md)（§2.7 同作业惩罚表、§3.4）。

## 6. 复现步骤

### 前置

```bash
# 1) 编译一个静态 fio 3.36（aarch64，给 guest 用）
#    脚本默认路径：/tmp/fioget/fio-fio-3.36/fio
#    guest 侧会被 strip 后注入，落盘约 1.7 MiB（aarch64 / static / stripped）
# 2) 宿主侧还需要一个能在宿主跑的 fio（x86_64）做基线，用 FIO= 覆盖路径即可
# 3) 准备 .config
cd <repo>
cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig
```

> 注：`/tmp/fioget/` 是临时目录，机器重启后会消失。镜像里那份 guest fio
> 二进制是持久的，可以随时取回：
> ```bash
> debugfs -R "dump /root/fiotest/fio /tmp/fio-from-img" disk.img
> ```

### A. 宿主基线（并发版）

```bash
cd fs/filesystems/kext4/test/fio
FIO=/path/to/host/fio bash run-fio-host.sh
# -> ../results/host-{write,prepare,nofsync,read}.json + host-fio.csv
```

`BASE_DIR` 默认是 `<repo>/host-fio-baseline`，**必须和 `disk.img` 在同一个
文件系统上**，才是同一块物理盘的对比（脚本里按相对层数算好了）。
非 root 时无法 `echo 3 > /proc/sys/vm/drop_caches`，读侧就是热页缓存口径，
CSV 里的 implementation 名会标成 `host-nvme-ext4-warm`（能丢缓存时是 `-cold`）。

### B. guest 侧（并发版）

```bash
cd fs/filesystems/kext4/test/fio
./run-fio-guest.sh inject        # 备份 disk.img -> disk.img.bak-fio，注入 fio/drive.sh/*.fio
```

然后**在宿主真实终端**（沙箱看不到 `/dev/kvm`）开机三次，每次在串口 shell 里敲：

```bash
# 开机 1：写侧基准 + 造读测试文件
make run ACCEL=y
sh /root/fiotest/drive.sh boot1      # prepare + write
exit                                 # init 退出 -> 内核 sync_filesystems() -> 断电

# 开机 2：读侧（必须新开机才是冷缓存）
make run ACCEL=y
sh /root/fiotest/drive.sh read
exit

# 开机 3：无 fsync 写 + 块层天花板
make run ACCEL=y
sh /root/fiotest/drive.sh boot2      # nofsync + blkdev
exit
```

最后回收：

```bash
./run-fio-guest.sh collect
# -> ../results/guest-{write,prepare,read,nofsync,blkdev}.json + guest-fio.csv
```

**为什么读侧必须换一次开机**：X-Kernel 里没有可用的丢缓存原语
（`posix_fadvise` / 非 DONTNEED 的 `madvise` / `sync_file_range` 基本都是
`Ok(0)` no-op），fio 的 `invalidate=1` 和 `drop_caches` 都不会真把页缓存丢掉。
同一次开机里先写后读，读到的是 page cache 命中，不是 KExt4 的读盘性能。
重新开机是唯一可靠的冷缓存手段。

**为什么结果写盘而不打串口**：init 退出时内核会 `sync_filesystems()` +
`detach_tree()` + `power_off()`，文件能安全落到 `disk.img`，宿主再用 debugfs
取回。串口只有 115200，传 JSON 太慢。

### C. 串行 / 单作业 A/B（guest 侧）

```bash
./run-fio-serial.sh inject     # 注入 kext4-wserial.fio / kext4-wsolo.fio
# 开机后在串口 shell 里（顺序建议先 solo 后 serial，solo 是零竞争锚点）：
cd /root/fiotest
./fio --output-format=json --output=out-wsolo.json   kext4-wsolo.fio
./fio --output-format=json --output=out-wserial.json kext4-wserial.fio
exit
./run-fio-serial.sh collect    # -> guest-wsolo.json / guest-wserial.json + guest-fio-serial.csv + 延迟对照表
```

> **不要重跑 `kext4-write.fio`**：它会覆盖 `out-write.json`，那是并发版的原始证据。
> 串行版用 `ws*` / `nfs*` / `solo4k` 前缀的独立文件名，就是为了让两版证据共存。

`collect` 会打印一张「并发 / 串行 / 单作业 / 并发无 fsync」的延迟对照表，
关键看 `W max`（最慢的一次 write）和 `S p50`（fsync 中位数）怎么变。

### D. 串行 A/B（宿主侧）

```bash
FIO=/path/to/host/fio bash run-fio-host-serial.sh
# -> host-{wserial,wsolo,nfserial}.json + host-fio-serial.csv + 六列对照表
```

产物已存在时会拒绝覆盖，加 `FORCE=1` 才重跑（保护并发版原始证据）。
脚本末尾会打印两张表：带 fsync 家族的六列对照
（宿主并发/串行/单作业 vs guest 并发/串行/单作业），以及无 fsync 家族
（用来验证并发惩罚是否只来自 fsync）。

### E. daily-v2 暖缓存套件（guest 侧）

作业文件移植自星驿测试平台（`starry-test-harness/tests/fio/jobs/ext4-daily-v2.fio`，
参数逐字节一致，只改了注释），不使用星驿自己的 `run.sh`（它把 JSON 打到
115200 波特率的串口、且逐 `--section=` 调用），改走本目录既有的
「一次调用 + `--output=` 写盘 + debugfs 回收」通路。

```bash
./run-fio-guest.sh inject        # 会顺带在镜像里建好 /root/fio-daily-v2 目录
```

**建议两次开机**（与星驿原流程一致：prepare 单独一次开机，保证暖缓存只来自
`pre_read=1` 而不是 prepare 残留）：

```bash
# 开机 1：造数据文件
make run ACCEL=y
sh /root/fiotest/drive.sh dailyprep    # 造 data.single / data.concurrent，各 32 MiB
exit

# 开机 2：主测（10 个作业 × 约 35 秒，共约 6~8 分钟）
make run ACCEL=y
sh /root/fiotest/drive.sh dailyv2
exit
```

回收：

```bash
./run-fio-guest.sh collect-daily
# -> ../results/guest-dailyv2.json + guest-fio-daily.csv
```

`collect-daily` 刻意只喂 `dailyv2` / `dailyprep` 两个文件、只写
`guest-fio-daily.csv`：暖缓存口径与主表（冷缓存/并发）的 `guest-fio.csv`
不能混。主 `collect` 也已改成显式文件列表，不会被 `guest-dailyv2.json` 污染。

⚠️ 读这批数字前先认清口径：`pre_read=1` 让数据全在页缓存里，量的是
**纯软件路径**；`mixed-rw-70-j4` 是 4 线程聚合吞吐。详见
[`../results/ANALYSIS.md`](../results/ANALYSIS.md) §2.11。

## 7. 结果

**全部数据表、分析与结论见
[`../results/ANALYSIS.md`](../results/ANALYSIS.md)。本 README 只讲怎么跑，
不放数字。**

本测试的产物落在 `../results/`（`guest-*.json` / `host-*.json` / `*.csv`），
文件清单与各文件对应哪种口径见 ANALYSIS.md 第 5 节。

两个提醒：

- 读任何数字前先分清**并发 / 串行 / 单作业**三种口径（第 5 节），
  `guest-fio.csv` 里的写侧数字全是并发口径。
- 宿主直测的数字与 guest 环境不可比，只能当量级参考；可直接对比的是
  同 VM 对照那批（`linux-*`），原因见 ANALYSIS.md §1.2。

## 8. 陷阱清单（复现时务必注意）

1. **`guest-fio-serial.csv` 有重名行。** 它把并发版（`guest-write.json`）和
   串行版（`guest-wserial.json`）合到了一张表，而两个 job 文件里的作业名
   **完全相同**（都叫 `seqwrite-4k` 等），CSV 里没法区分。
   前 5 行是并发、6~10 行是串行、第 11 行是 solo。
   `run-fio-serial.sh` 的正常路径只喂 `wserial` + `wsolo` 两个文件（6 行）；
   现在这份 11 行的是当时为了对照手工多喂了一个文件生成的。
   **要准确对比请直接读 JSON，别信这张 CSV。**
2. **`host-fio.csv` 会被通配符污染。** `run-fio-host.sh` 末尾用
   `host-*.json` 重算 CSV，会把串行版产物一起吃进去。所以
   `run-fio-host-serial.sh` 单独写 `host-fio-serial.csv` 且不动 `host-fio.csv`。
   现有 `host-fio.csv`（19 行、`host-nvme-ext4-warm`）是串行版之前生成的干净版本。
   **重跑 `run-fio-host.sh` 前先把串行版 JSON 挪走，或改成显式文件列表。**
3. **`kext4-blkdev.fio` 故意不在宿主跑**：它读的是 guest 的 `/dev/vda`，
   宿主上没有对应物（宿主盘是 `nvme0n1p5` 且挂着根文件系统），
   拿它做基线口径不成立。
4. **操作 `disk.img` 前必须确认 QEMU 已退出**，否则宿主 debugfs 与 guest
   同时写会损坏文件系统。
5. **`disk.img.bak-fio` 是 `inject` 时那份最初备份，绝不要被覆盖**
   （脚本里已做「存在即跳过」）。它是 09-25 的快照，**不含**之后产生的
   fio 证据，从它恢复会丢数据。
6. **读侧数据只在「新一次开机」下有效**。同一次开机里先写后读得到的是页缓存命中。
7. **`ACCEL=y` 不等于 KVM 生效**。xkmake 探测不到 `/dev/kvm` 会静默退回 TCG。
   判定方法：QEMU 命令行里是否出现 `-accel kvm`（TCG 时 `-cpu` 是 `cortex-a76`
   而不是 `host`）。
8. **ext4 日志重放会静默回滚 debugfs 注入。** 用 `poweroff -f` 硬断电后，
   镜像里可能留有未 checkpoint 的 ext4 日志；下次挂载时内核重放日志，会把
   `debugfs -w` 注入的文件**覆盖回旧版本**。症状：guest 里跑的还是旧脚本，
   串口日志出现旧 usage / 不认识新 phase。`Filesystem state: clean` 不代表
   日志已重放完。修法：`inject` 前先 `e2fsck -fy $IMG` 强制重放并清空日志，
   再注入。详细取证过程见
   [`../../../linux/README.md`](../../../linux/README.md) 第 9 节坑 9。

## 9. 口径局限

宿主直测和 guest 内 KExt4 之间隔着一堆变量（页缓存层数、virtio-blk、
QEMU 后端、CPU 架构等），宿主口径的数字只能读作量级参考。完整的口径
说明、哪些数字可直接比、哪些只能参考、以及本测试的其它局限，见
[`../results/ANALYSIS.md`](../results/ANALYSIS.md) §1.2 与 §4。
