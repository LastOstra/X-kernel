# Linux ext4 同 VM 对照测试（QEMU/KVM aarch64 + fio）

## 1. 测试目标

在一台**与 X-Kernel 完全相同配置**的 QEMU/KVM 虚拟机里启动真 Linux 内核，
挂载**同一份 `disk.img`**，用**同一个 fio-3.36** 跑**同一批 `.fio` 作业文件**，
得到 Linux ext4 在这个环境下的性能数字。

> **唯一变量是内核里的文件系统实现（Linux ext4 vs KExt4）。**

这样做是为了排除环境干扰。如果基线是在宿主上直测的（宿主页缓存 + 宿主 NVMe +
宿主 ext4 + x86_64 原生 fio），被测对象却跑在 guest 里（QEMU 页缓存 +
virtio-blk + raw 后端 + aarch64 静态 fio + vCPU 调度），两者相减里混着一堆和
文件系统无关的变量，得出的倍数说明不了实现本身的差距。本测试把这些变量全部消掉。

## 2. 对照数据从哪来

本测试**只产生 Linux 侧的数据**（`../kext4/test/results/linux-fio.csv`）。
KExt4 侧的对照数字取自另一项独立的 fio 端到端测试，见
[`../kext4/test/fio/README.md`](../kext4/test/fio/README.md)——那项测试的 guest
侧环境（QEMU 参数、`disk.img`、fio 二进制、作业文件）与本测试逐项相同，所以
两边的数据可以直接并排。

本测试复用了那项测试的两样东西：

- `../kext4/test/fio/parse-fio.py`：把 fio JSON 压成 7 字段 CSV；
- 镜像里 `/root/fiotest/kext4-*.fio`：**字节完全相同**的作业文件副本
  （本测试只检查不重复注入）。并发版 5 个由那项测试的 `run-fio-guest.sh inject`
  注入；串行版 `kext4-wserial.fio` / `kext4-wsolo.fio` 由 `run-fio-serial.sh
  inject` 注入，`run serial` 前会检查这两个文件在不在；daily-v2 的
  `kext4-dailyv2.fio` / `kext4-dailyprep.fio` 及 `/root/fio-daily-v2` 目录由
  `run-fio-guest.sh inject` 注入，`run dailyprep` / `run dailyv2` 前会检查。

因此两边的作业定义天然一致。除此之外，脚本、口径、产物都是独立的。

## 3. 目录内容

```
fs/filesystems/linux/
├── README.md            本文件
├── run-linux.sh         启动器：用与 X-Kernel 逐项对齐的 QEMU 参数启动这份 Linux 内核
├── drive-linux.sh       guest 内脚本：以 PID 1 身份跑 fio，结果写回 disk.img
├── run-fio-linux.sh     总控：inject / run / all / collect / collect-serial / verify / restore
├── linux/               Linux 内核源码树（7.3.0-rc3，第三方下载，未纳入版本控制）
├── build-arm64/         内核编译输出，arch/arm64/boot/Image（52,308,480 字节）
├── rsext4/              与本测试无关，是组件级 bench 的被测对象之一
├── ext4_rs/             同上
├── ext4/                参考资料
└── rust-fs-ext4/        参考资料
```

`rsext4/`、`ext4_rs/`、`ext4/`、`rust-fs-ext4/` 属于另一项测试
（[`../kext4/test/README.md`](../kext4/test/README.md)），只是恰好放在同一棵
目录树下，本文件不涉及。

> **注意：整个 `fs/filesystems/linux/` 被 `.gitignore` 第 58 行
> `/fs/filesystems/linux/` 忽略。** 这意味着本 README、三个脚本和编译好的
> `Image` 都不在版本控制里。见第 10 节。

## 4. 启动参数与 X-Kernel 逐项对齐

`xtask/xkmake/src/qemu.rs` 里 kplat-aarch64 用的是：

```
-cpu host -accel kvm -machine virt,gic-version=3 -m 1g -smp 4
-device virtio-blk-pci,drive=disk0
-drive id=disk0,if=none,format=raw,file=disk.img -nographic
```

`run-linux.sh` 完全照抄，唯一差别是 Linux 需要 `-append` 指定 `root=` 和
`console=`：

```
root=/dev/vda rw rootwait console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1
```

关键环境变量：

| 变量 | 默认 | 作用 |
| --- | --- | --- |
| `DISK_IMG` | `$REPO/disk.img` | 要挂的盘。**做测试必须显式指向副本**，见第 9 节坑 1 |
| `PERSIST` | 未设置 | 设置后直写 `$DISK_IMG`；不设则 `snapshot=on`，改动落到临时 overlay |
| `EXTRA_APPEND` | 空 | 追加到 cmdline，本测试用它注入 `init=` |
| `BUILD` | `$HERE/build-arm64` | 内核编译输出目录 |
| `HOSTFWD_PORT` | 61005 | ssh 转发端口（本测试不用） |

命令行开关：`--tcg`（无 `/dev/kvm` 时纯软件模拟）、`--shell`（`init=/bin/sh`，
只验证「内核 + virtio-blk + ext4」通不通，排除 rootfs 服务脚本干扰）。

### 内核怎么编译出来的

```bash
cd fs/filesystems/linux
make O=../build-arm64 ARCH=arm64 defconfig
make O=../build-arm64 ARCH=arm64 -j$(nproc) Image
```

## 5. 全自动的原理：`init=` 注入

X-Kernel 侧的 fio 测试每次开机都要人在串口里手敲命令，因为 X-Kernel 的 PID 1
是 `entry/src/init.sh`（`include_str!` 编译进内核），而且 `qemu.rs` 的 aarch64
分支根本没有 `-append`，没法从外面换 init。

Linux 可以，所以本测试是**全自动、无需交互**的：

```bash
PERSIST=1 DISK_IMG="$IMG" \
EXTRA_APPEND=" init=/root/fiotest/drive-linux.sh phase=$boot" \
    ./run-linux.sh
```

`init=` 让内核直接把 `drive-linux.sh` 当 PID 1 执行。phase 的传递利用了 Linux
的一个既有行为：**cmdline 里带 `=` 的未知参数会被当成环境变量传给 init**，
所以脚本直接读 `$phase`；读不到时再从 `/proc/cmdline` 里 `sed` 一遍兜底。

脚本跑完自己 `sync; sync; poweroff -f`，宿主侧既不用交互投喂，也不用猜内核启动
要多久。`run_one_boot` 靠串口日志里的完成标记（`BOOT1_ALL_DONE` /
`READ_ALL_DONE` / `BOOT2_ALL_DONE` / `SERIAL_ALL_DONE` / `DAILYPRE_ALL_DONE` /
`DAILYV2_ALL_DONE` + `LINUX_FIO_SHUTDOWN`）判定这一轮是否真的跑完。

### 开机批次

| phase | 跑的作业 | 为什么要单独一次开机 |
| --- | --- | --- |
| `boot1` | `prepare` + `write` | 写侧基准；`prepare` 顺带造出读测试要用的文件 |
| `read` | `read` | **冷缓存读必须是新的一次开机**。同一次开机里先写后读命中的是页缓存，测出来的是内存带宽 |
| `boot2` | `nofsync` + `blkdev` | `nofsync` 拆开 fsync 开销，`blkdev` 直接读裸 `/dev/vda` 拿块层天花板 |
| `serial` | `wserial` + `wsolo` + `nfserial` | 串行 A/B 补测。三个作业文件都带 `unlink=1`，各自收尾删文件，所以能在一次开机里连跑；已有 `out-linux-<job>.json` 的作业自动跳过（防止重跑覆盖已归档证据）。顺序照抄 KExt4 侧 `run-fio-serial.sh` 的 `PHASES=(wserial wsolo nfserial)`，同序才能对表 |
| `selftest` | 256 KiB 微型写 | 只验证「注入 → 跑 fio → JSON 落盘 → 宿主 dump → parse」链路通不通，**不产生可比数据** |
| `dailyprep` | `kext4-dailyprep.fio` | daily-v2 造文件（`data.single` / `data.concurrent`，各 32 MiB），秒级。结果写 `out-linux-dailyprep.json`，**不计入正式对比** |
| `dailyv2` | `kext4-dailyv2.fio` | daily-v2 暖缓存主测：10 个作业 × 约 35 秒，共约 6 分钟。移植自星驿 `ext4-daily-v2.fio`，口径见 KExt4 侧 [`../kext4/test/fio/README.md`](../kext4/test/fio/README.md) §6.E |

`serial` / `dailyprep` / `dailyv2` 刻意**不并入 `all`**：`all` 重跑会覆盖并发版
原始证据，这三项是补测性质，单独用 `run serial` / `run dailyprep` /
`run dailyv2` 触发。

## 6. 复现步骤

前置条件：宿主有 `/dev/kvm`（沙箱里没有，必须在真实终端跑）、`debugfs`、
`dumpe2fs`、`python3`；镜像里已经有 `fio` 和 5 个 `kext4-*.fio` 作业文件
（由 `../kext4/test/fio/run-fio-guest.sh inject` 注入，本脚本的 inject 会检查，
缺了就报错让你先去跑那一步）。

```bash
# 0. 用副本，别碰原盘（原盘里有另一项测试的 out-*.json 证据）
cp --sparse=always /home/tian/桌面/x-kernel/disk.img /tmp/disk-linux-fio.img
cd /home/tian/桌面/x-kernel/fs/filesystems/linux
export IMG=/tmp/disk-linux-fio.img

# 1. 备份 + 记录 ext4 元数据基线 + 注入 drive-linux.sh
./run-fio-linux.sh inject

# 2. 三次开机全自动跑完（宿主真实终端）
./run-fio-linux.sh all

# 3. 从镜像里 dump out-linux-*.json，压成 CSV
./run-fio-linux.sh collect

# 4. 验收：镜像有没有被写坏
./run-fio-linux.sh verify

# 5. 串行 A/B 补测（可选，独立于 all/collect）
#    前置：镜像里要先有 kext4-wserial.fio / kext4-wsolo.fio，
#    由 ../kext4/test/fio/run-fio-serial.sh inject 注入（本脚本会检查并给出指引）
./run-fio-linux.sh run serial
./run-fio-linux.sh collect-serial

# 6. daily-v2 暖缓存补测（可选，独立于 all/collect）
#    前置：镜像里要先有 kext4-dailyv2.fio / kext4-dailyprep.fio 与
#    /root/fio-daily-v2 目录，由 ../kext4/test/fio/run-fio-guest.sh inject 注入
./run-fio-linux.sh run dailyprep     # 造数据文件，秒级
./run-fio-linux.sh run dailyv2       # 10 作业 × 约 35 秒，共约 6 分钟
./run-fio-linux.sh collect-daily     # -> linux-fio-daily.csv（独立 CSV，不混入主表）
```

产物（都落在 `../kext4/test/results/`）：

| 文件 | 内容 |
| --- | --- |
| `linux-fio.csv` | 7 字段 CSV，23 行，`implementation=linux-ext4-guest` |
| `linux-guest-{prepare,write,read,nofsync,blkdev}.json` | fio 原始 JSON |
| `linux-{boot1,read,boot2,selftest}.console.log` | 每次开机的完整串口日志（含环境块） |
| `linux-img-before.txt` | inject 时的 ext4 超级块基线 |
| `linux-fio-serial.csv` | **串行口径**，6 行（wserial 5 + wsolo 1），`implementation=linux-ext4-guest-serial` |
| `linux-guest-{wserial,wsolo}.json` | 串行 / 单作业的 fio 原始 JSON |
| `linux-serial.console.log` | `serial` 那次开机的串口日志 |
| `linux-fio-daily.csv` | **daily-v2 暖缓存口径**，14 行（前 2 行是 prepare 造文件，非测试数据），`implementation=linux-ext4-guest-daily` |
| `linux-guest-{dailyv2,dailyprep}.json` | daily-v2 主测 / 造文件的原始 JSON |
| `linux-{dailyv2,dailyprep}.console.log` | daily-v2 两次开机的串口日志 |

串行产物刻意写**独立的 `linux-fio-serial.csv`**，daily-v2 产物写**独立的
`linux-fio-daily.csv`**，都不并入 `linux-fio.csv`：两个
job 文件里的作业名完全相同（都叫 `seqwrite-4k` 等），混进一张表就没法区分了
（KExt4 侧的 `guest-fio-serial.csv` 就踩过这个坑，见
[`../kext4/test/fio/README.md`](../kext4/test/fio/README.md) 第 8 节陷阱 1）。

CSV 字段：

```
implementation,workload,block_size_bytes,size_bytes,round,elapsed_s,throughput_mib_s
```

`restore` 子命令可以从 `$IMG.bak-linux-fio` 还原（必须显式加 `yes`：
`./run-fio-linux.sh restore yes`）。

### 三条硬约束

1. **`run` 必须直写（`PERSIST=1`）**。`run-linux.sh` 默认的 `snapshot=on` 会把
   写入导到一个创建后即 `unlink` 的临时 qcow2 overlay（落在 `/tmp` → `/var/tmp`，
   和 `disk.img` 甚至不在同一个分区），而 X-Kernel 侧是 `format=raw` 直写。
   介质路径不同 → 数据系统性失真，而且结果 JSON 也 dump 不回来。
2. **直写前先备份**。安全靠备份，公平靠直写，两者不冲突。`run`/`all` 会检查备份
   存在，没有就拒绝执行。
3. **`inject` 前必须 `e2fsck -fy` 重放日志**。`debugfs -w` 绕过 jbd2 直接改盘，
   而 guest 的 `poweroff -f` 是硬断电、必然留下未 checkpoint 的日志；下次挂载时
   内核重放日志会把刚注入的文件**覆盖回旧版本**。脚本里已内置这一步。
   详见第 9 节坑 9。

## 7. 实测运行环境

来自 `../kext4/test/results/linux-boot1.console.log` 的环境块（`drive-linux.sh` 每次开机都打印，
专门用来和 KExt4 那侧对表）：

```
Linux version 7.3.0-rc3-00078-g9b87fdc9af2f-dirty (tian@tian-pc)
  (gcc (openKylin 12.3.0-1ok3k0.1) 12.3.0, GNU ld (GNU Binutils for Kylin) 2.41)
  #1 SMP PREEMPT Mon Sep 28 09:36:52 CST 2026
cmdline: root=/dev/vda rw rootwait console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1
         init=/root/fiotest/drive-linux.sh phase=boot1
cpus: 4   MemTotal: 987388 kB
fio-3.36
root=/dev/vda ext4 rw
QEMU: -cpu host -accel kvm -machine virt,gic-version=3 -m 1g -smp 4 + virtio-blk
```

对照 KExt4 侧：同样 4 vCPU、1 GiB、KVM、virtio-blk、同一份 `disk.img` 副本、
同一个 aarch64 静态 fio-3.36、同一批作业文件。**这就是本测试要的「只剩一个变量」。**

## 8. 结果

**全部数据表、分析与结论见
[`../kext4/test/results/ANALYSIS.md`](../kext4/test/results/ANALYSIS.md)。
本 README 只讲怎么跑，不放数字。**

本测试的产物（`linux-*` 前缀）与 KExt4 侧产物落在同一个
`../kext4/test/results/` 目录，文件清单与各文件对应哪种口径（并发 / 串行 /
单作业）见 ANALYSIS.md 第 5 节与 §1.1。读任何数字前先分清口径，两套口径
不要混着比。

## 9. 踩过的坑（复现前必读）

1. **`DISK_IMG` 必须显式传，不能靠 `run-linux.sh` 的默认值。**
   `run-fio-linux.sh` 内部变量叫 `IMG`，`run-linux.sh` 读的是 `DISK_IMG` 且默认
   回退到 `$REPO/disk.img`（原始镜像）。早期版本 `run_one_boot` 没传 `DISK_IMG`，
   导致 inject 注入到副本、run 却启动原盘 → 原盘里没有 `drive-linux.sh` →
   `Kernel panic: No working init found` / `error -2 (ENOENT)`。现在脚本里是：

   ```bash
   PERSIST=1 HOSTFWD_PORT="$port" DISK_IMG="$IMG" \
   EXTRA_APPEND=" init=$GUEST_DIR/drive-linux.sh phase=$boot" \
       "$HERE/run-linux.sh" "$@" < /dev/null 2>&1 | tee "$log" || true
   ```

   那一行 `DISK_IMG="$IMG"` 是这个 bug 的修复，改脚本时别删。
   `../kext4/test/results/linux-selftest.console.log` + `linux-guest-selftest.json`
   就是修复后跑通链路的自检留痕。

2. **原盘 `/home/tian/桌面/x-kernel/disk.img` 已经被早期一次失败启动改过了。**
   证据见 `../kext4/test/results/linux-img-before.txt`：`Mount count: 2`、
   `Last mount time: Mon Sep 28 11:28:32 2026`。文件系统 `state: clean`、数据
   完好，另一项测试的 `out-*.json` 证据都在，但**不要用 `disk.img.bak-fio` 去
   恢复**——那份备份是 09-25 的旧快照，恢复会丢掉 09-26 之后写入的证据。
   此后所有正式测试都用副本 `/tmp/disk-linux-fio.img`
   （备份 `/tmp/disk-linux-fio.img.bak-linux-fio`，2,147,483,648 字节）。

3. **`debugfs` 操作镜像前必须确认 QEMU 已退出。** QEMU 还开着盘的时候用
   `debugfs -w` 写镜像会和 guest 的写入互相覆盖。注入/取回前先 `pgrep qemu`
   拦一道。

4. **沙箱里 `/dev` 被屏蔽，loop 挂载不可用**，所以注入和取回只能用
   `debugfs -w`（写）和 `debugfs -R "dump ..."`（读）。另外 `debugfs` 的 `write`
   命令用**源文件名**当目标名，所以要先 staging 成想要的名字；`sif ... mode`
   必须带 regular 位 `0100000`（写 `0100755`），只写 `0755` 会把文件类型字段清掉。

5. **`poweroff -f` 不走 shutdown 流程，不会 sync。** 所以 `drive-linux.sh` 在
   关机前显式 `sync; sync`，而且每个 `run_job` 之后也 `sync` 一次——否则 JSON
   落不了盘，宿主 `debugfs dump` 不到。（X-Kernel 侧靠的是 init 退出时内核
   `sync_filesystems()` 兜底，两边机制不同。）

6. **沙箱里没有 `/dev/kvm`，`run`/`all` 必须在宿主真实终端执行。** 只想验证脚本
   链路用 `./run-fio-linux.sh run selftest --tcg`（TCG 纯软件模拟，慢但能启动）。
   注意 `--tcg` 跑出来的性能数据**不可用于对比**，只有链路验证价值。

7. **别在 PID 1 的 shell 里敲 `exit`**（`--shell` 模式下）——init 一死内核必 panic。
   关机用 `poweroff -f`，强退 QEMU 用串口转义 `Ctrl-a x`。

8. **`../kext4/test/results/` 是多套测试共用的产物目录**，`linux-*` 前缀才属于
   本测试；`guest-*` / `host-*` 属于
   [`../kext4/test/fio/`](../kext4/test/fio/README.md)，`all.csv` / `kext4.csv` /
   `rsext4.csv` / `ext4_rs.csv` 属于
   [`../kext4/test/`](../kext4/test/README.md)。别跨前缀混算。

9. **⚠️ ext4 日志重放会静默回滚 `debugfs` 注入。** 这个坑最难查，因为宿主侧
   所有校验都是通过的。

   链条：guest 跑完是 `poweroff -f` **硬断电** → 必然留下未 checkpoint 的 jbd2
   日志 → `debugfs -w` 是绕过日志直接改磁盘块的 → 下一次开机挂载时内核
   `EXT4-fs (vda): recovery complete` 重放日志，**把刚注入的文件覆盖回旧版本**。

   实测症状：宿主 `debugfs dump` 出来 `diff` 一致、字节数正确，但 guest 里跑的
   是上一版脚本，串口日志尾部是

   ```
   Run /root/fiotest/drive-linux.sh as init process
   LINUX_FIO_ENV phase=serial
   用法: phase=boot1|read|boot2|selftest          ← 旧版脚本，不认识 serial
   Kernel panic - not syncing: Attempted to kill init! exitcode=0x00000200
   ```

   `exitcode=0x00000200` 就是 `exit 2`（未知 phase 落到 `*)` 分支），而它是
   PID 1，init 一死内核必 panic。

   **三重取证方法**（用来确认是这个坑而不是脚本没改对）：
   - 挂载日志里出现 `recovery complete`；
   - `dumpe2fs -h` 的 `Journal sequence` 前后有前进（实测 0x1d4 → 0x1ee）；
   - `debugfs -R "ls -l /root/fiotest"` 看到的字节数/时间戳是**旧版**的。

   **修法：`inject` 前无条件跑一次 `e2fsck -fy`**（重放日志 + checkpoint +
   修正计数），已在 `do_inject` 里内置。退出码 0/1/2 都算正常（1=已修正、
   2=已修正建议重启），≥4 表示仍有未修正错误，脚本会中止并提示 `restore yes`。

   **两个反直觉的点**：
   - `dumpe2fs -h` 的 `Filesystem state: clean` **不能**当作「无需重放」的判据
     ——硬断电后它照样报 clean。可靠判据是 `e2fsck -fn` 是否输出
     「警告：跳过日志恢复流程」。
   - `e2fsck -fn`（只读）在需要重放时会顺带报一堆位图/计数不一致并以 exit 4
     退出，那是日志未重放的**正常表象**，不是文件系统坏了；`e2fsck -fy` 一把
     之后再跑 `-fn` 就全过了。

10. **`collect` / `collect-serial` 报「镜像里没有 out-linux-*.json」时，先
    `e2fsck -fy $IMG` 再重试**。这是坑 9 的反向表现：guest 已经 `sync; sync`
    过，数据在日志里但还没 checkpoint 到主块位，`debugfs`（不重放日志）看不到。

## 10. 已知限制与披露

1. **本目录整体被 `.gitignore` 忽略。** `.gitignore` 第 58 行是
   `/fs/filesystems/linux/`，`git check-ignore` 可验证。后果：本 README、三个脚本、
   编译好的 `Image` 都不在版本控制里，换机器/换分支就没了（内核源码树和 build
   输出被忽略是合理的，脚本和文档不该被忽略）。要让它们进版本控制，需要把那一行
   改成目录内容通配再加例外：

   ```gitignore
   # 改前（当前形态下否定模式无效，因为父目录本身被排除）
   /fs/filesystems/linux/

   # 改后
   /fs/filesystems/linux/*
   !/fs/filesystems/linux/README.md
   !/fs/filesystems/linux/run-linux.sh
   !/fs/filesystems/linux/drive-linux.sh
   !/fs/filesystems/linux/run-fio-linux.sh
   ```

   **这是需要人决定的改动，脚本没有自动改 `.gitignore`。** 在被改掉之前，
   请把这三个脚本和 README 另行备份。

2. **Linux 侧还缺「无 fsync 串行」（nfserial）对照。** 并发、串行、单作业
   三个口径都已跑完；要补 nfserial 的话给 `drive-linux.sh` 的 `serial)` 分支
   再加一个 `run_job nfserial` 即可。各口径的覆盖情况见 ANALYSIS.md §4。

3. **Linux 内核是 `-dirty` 的 7.3.0-rc3**（`#1 SMP PREEMPT`，defconfig，无额外
   调优），KExt4 侧是 X-Kernel 当前工作树。两边都不是发行版调优配置，属于
   「同等未调优」，但严格说不是同一个成熟度级别。

4. **`direct=0`（buffered IO）是刻意的**，不能用 `direct=1` 或 `libaio`：
   X-Kernel 对 `O_DIRECT` 是静默假阳性（不报错但走的还是缓存路径），用 direct
   会得到一个假的「KExt4 很快」。代价是两边都含页缓存，但这正是同口径对比的
   意义所在。

5. **`size=8m` 的作业规模很小**，单次运行最短只有几十毫秒，会撞到 fio 计时
   精度上限（615.38 MiB/s 这类反复出现的数字就是 8 MiB / 0.013 s 的整除结果），
   受影响的数据只能当下界读。Linux 侧只跑了 1 轮（KExt4 侧的串行 A/B 跑了
   3 轮）。哪些数字受影响、怎么读，见 ANALYSIS.md §1.3。

6. **本目录的 `ext4_rs/` 被另一项测试打了补丁**（`get_last_extent()` depth=0
   崩溃，改动在 `ext4_rs/src/ext4_impls/inode.rs`），与本测试无关但同在此目录树下，
   披露见 [`../kext4/test/README.md`](../kext4/test/README.md)。

7. **结果文件命名刻意错开**：本测试写 `out-linux-<job>.json`，不碰另一项测试
   留在镜像里的 `out-<job>.json` 证据，两套原始 JSON 在同一份镜像里共存。
