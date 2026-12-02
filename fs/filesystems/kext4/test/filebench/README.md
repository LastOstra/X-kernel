# KExt4 filebench 负载级测试 —— X-Kernel（QEMU guest）

## 1. 测试目标

fio 套（`../fio/`）测的是裸 IO 原语（read/write/fsync 各自的吞吐和延迟）；
filebench 测的是**文件系统级负载画像**：用 WML 脚本把 create / delete /
append / read / stat / fsync 组合成真实应用的访问模式（文件服务器、
邮件服务器、Web 服务器……），回答：

> **KExt4 跑真实负载时表现如何？元数据操作（create/delete/stat）是不是瓶颈？**

被测链路与 fio 套完全一致：

```
filebench → syscall → VFS → KExt4 → 页缓存 → 块层 → virtio-blk → disk.img
```

## 2. 目录结构

| 路径 | 跑在哪 | 作用 |
|---|---|---|
| `build-filebench.sh` | 宿主 | 用 `filebench-src/` 源码 → 打 `patches/` → autoreconf → 交叉编译，产物直接落本目录 `filebench-aarch64`（中间产物在 `build/`） |
| `filebench-src/` | — | filebench 上游源码（已入库，保持未打补丁的干净状态） |
| `filebench-aarch64` | guest | **静态 musl aarch64 二进制**，两个 runner 的默认路径。全部文件都在本目录，不用 `/var/tmp` 之类的系统临时目录 |
| `patches/0001-*.patch` | — | 去掉 libtool 和 cvars 子目录构建（沙箱/精简环境没有 libtool） |
| `patches/0002-*.patch` | — | **修 3 处超大栈帧**（不改必爆栈，见 §4.1） |
| `patches/0003-*.patch` | — | 把 `cvar-gamma` 静态链进二进制（guest 没有动态加载器，见 §4.3） |
| `patches/0004-*.patch` | — | **缩小共享内存池**：177 MB → 7.7 MB（不改必 OOM，见 §4.4） |
| `workloads/*.f` | guest | 9 个 kext4 适配版负载（见 §3） |
| `run-filebench-guest.sh` | 宿主 | `inject` / `clean` / `collect`：用 debugfs 把二进制和负载注入 `disk.img`，跑完 dump 回日志 |
| `drive.sh` | **guest 内** | 注入到 `/root/fbtest/drive.sh`，串口 shell 里手动执行 |
| `run-filebench-linux.py` | 宿主 | Linux 对照组 runner（见 §8） |
| `drive-linux.sh` | guest | Linux 对照组 driver（见 §8） |
| `../results/guest-filebench-*.log` | 宿主 | collect 取回的完整输出（IO Summary + Per-Operation Breakdown） |

## 3. 负载清单与规模依据

kext4 在 guest 的实测吞吐（`../results/guest-fio.csv`）：**带 fsync 顺序写
仅 ~2.3 MiB/s**，无 fsync 写 83–350 MiB/s，读 13–61 MiB/s。上游默认规模
（GB 级文件集、50–100 线程）要跑数小时甚至跑不完，全部按此缩小：

| 负载 | 上游规模 | 适配后 | 考察点 |
|---|---|---|---|
| `smoke.f` | （自加） | 1×1 MiB 文件，累计写满 64 MiB 即停（`firstdone` 模式，见 §4.5） | 环境可用性：shm、信号量、IO 全链路 |
| `fileserver.f` | 10000×128k，50 线程 | 500×64k，8 线程，30 s | 元数据混合操作 + gamma 文件大小分布 |
| `varmail.f` | 1000×16k，16 线程 | 200×16k，4 线程，30 s | **fsync 密集**（每迭代 2 次 fsync），kext4 最痛的路径 |
| `webserver.f` | 1000×16k，100 线程，60 s | 200×16k，8 线程，**8 s**（内存预算硬上界，见 §4.5） | 读多写少 + 只读文件集 + 日志 append |
| `singlestreamwrite.f` | 无 size、**无 run**、无界顺序写 | 32 MiB 文件反复整体重写（create→writewhole→delete 循环），30 s | 顺序写吞吐（对标 fio seqwrite-nofsync） |
| `singlestreamread.f` | 5g | 32 MiB，30 s | 顺序读吞吐 |
| `randomwrite.f` | 5g | 32 MiB，8k，30 s | 随机写 |
| `randomread.f` | 5g | 32 MiB，8k，30 s | 随机读 |
| `createfiles.f` | 50000×16k，16 线程 | 2000×16k，4 线程 | 纯创建吞吐（firstdone 模式，2000 条目建完即退） |

统一约定：`$dir=/root/fbtest/data`；不用 `directio`（kext4 的 O_DIRECT
未验证）；上游 `singlestream*.f` 缺 `run` 语句（只加载 personality 就退出），
适配版补上。**凡是累计写入量无界的负载都必须封顶**，理由见 §4.5。

## 4. 让 filebench 在 X-Kernel 上跑起来必须做的改动

### 4.1 栈补丁（0002）—— 不改必爆栈

X-Kernel 用户栈固定 **512 KiB 且不可增长**；musl 的
`pthread_create(&tid, NULL, ...)`（filebench 全部传 NULL 属性）默认线程栈
只有 **128 KiB**。而上游源码里有三处超大栈数组：

| 位置 | 原代码 | 问题 | 修法 |
|---|---|---|---|
| `ipc.c` | `char tmpbuf[MB]` | 1 MiB 栈帧 > 整个用户栈 | 改 `static`（内容无所谓的擦除缓冲） |
| `misc.c` | `char line[131072]; char buf[131072]` | 日志函数单帧 256 KiB，任何线程里一调就爆 | 缩到 8192 并把 `vsprintf` 换 `vsnprintf` |
| `fileset.c` | `char *dirs[65536]` | 512 KiB 指针数组 = 整个栈 | 改堆分配 + `MAXPATHLEN` 上限 + 双出口 `free` |

验证方式：宿主就是 aarch64，交叉编译出的静态二进制直接在宿主
`ulimit -s 512`（512 KiB 栈）下跑通全部 9 个负载——与 X-Kernel 用户栈
同量级，补丁有效性已被证明。

### 4.2 SysV 信号量开关 —— X-Kernel 没有 semget/semop

`core/ksyscall` 的 dispatch 表里只有 `msgget`(697) / `shmget`(714)，
**没有 semget/semop/semctl**。filebench 的 configure 探测到宿主有 SysV
信号量就会用（`HAVE_SYSV_SEM` / `HAVE_SEM_RMID`），到 guest 里全是 ENOSYS。
`build-filebench.sh` 在 configure 时传 `ac_cv_func_semget=no` 并在生成
`config.h` 后 sed 掉这两个开关，强制走 POSIX `sem_init(pshared=1)`
（共享内存里的匿名信号量），X-Kernel 的 musl 路径支持。

### 4.3 cvar-gamma 静态内联（0003）—— guest 没有动态加载器

`fileserver/varmail/webserver` 的文件大小用 `cvar(type=cvar-gamma,...)`
描述 gamma 分布，上游把它做成 `dlopen` 的 libtool 插件。静态 musl 二进制
dlopen 不了，X-Kernel 里更没有 .so 加载这回事。补丁把 `cvars/cvar-gamma.c`
（自包含，只依赖同目录 `cvar_tokens.c`）直接编进主二进制，符号重命名为
`builtin_gamma_*`，并在 `fb_cvar.c` 里：目录打不开时注册内建 gamma、
dlopen 失败时回退到静态 ops 表。**workload 脚本无需为此改一个字符**，
上游语义原样保留。

### 4.4 共享内存池缩容（0004）—— 不改必 OOM（真机已复现）

`ipc_init()` **不走 shmget**，而是 `mkstemp("/tmp/filebench-shm-XXXXXX")`
→ `lseek(sizeof(filebench_shm_t))` → `write(1 MB)` → `mmap(MAP_SHARED)`，
即在一个**位于被测文件系统上的普通文件**里建共享内存。上游池容量按
「百万级文件条目」设计，`sizeof(filebench_shm_t)` 因此高达 **176.8 MB**：

| 成员 | 元素大小 | 上游容量 | 占用 |
|---|---|---|---|
| `shm_filesetentry[]` | 96 B | `FILEBENCH_NFILESETENTRIES` = 1024×1024 | 96.0 MB |
| `shm_bitmap[10][]` | 4 B (int) × 10 | 同上 | 40.0 MB |
| `shm_flowop[]` | 1312 B | `FILEBENCH_NFLOWOPS` = 16×1024 | 20.5 MB |
| `shm_filesetpaths[]` | 16 B | `NFILESETENTRIES × FSE_MAXPATHLEN` | 16.0 MB |
| `shm_threadflow[]` | 2960 B | `FILEBENCH_NTHREADFLOWS` = 1024 | 3.0 MB |
| `shm_fileset[]` | 66368 B | `FILEBENCH_NFILESETS` = 16 | 1.0 MB |
| `shm_procflow[]` | 200 B | `FILEBENCH_NPROCFLOWS` = 1024 | 0.2 MB |
| 其余（`var` / `avd` / `randdist` / `cvar` / 标量） | — | — | ~0.1 MB |

其中 **40.0 MB 在 `ipc_init()` 里就被 `memset` 到 `shm_marker`**——启动即
变成脏页钉死，且后端文件在 kext4 上，写回还要再吃一遍页缓存。guest 只有
`-m 1g`（见 `../../results/kext4.log` 的 QEMU 命令行），负载一开始写数据
就把 buddy 掏空：

```
kalloc::pcp:168  pcp refill(NR=1, COUNT=12): buddy.allocate_pages(1 pages) failed
posix_process::runtime:99  segfault at VA:0x4308a0 ... outcome=OutOfMemory
filebench: 2.490: Unexpected Process termination Code 11
filebench: 3.490: NO VALID RESULTS!
```

连 `smoke`（只写 1 MiB）都死，是「固定开销致死」而非「负载太大」的铁证。
补丁把四个池容量常量缩到本套件实际需要的量级（最多 2000 个文件条目、
8 线程、几十个 flowop）：

| 常量 | 上游 | 补丁后 | 依据 |
|---|---|---|---|
| `FILEBENCH_NFILESETENTRIES` | 1024×1024 | 16×1024 | 最大文件集是 `createfiles.f` 的 2000 条目 |
| `FILEBENCH_NPROCFLOWS` | 1024 | 128 | 每个负载 1 个 `define process` |
| `FILEBENCH_NTHREADFLOWS` | 1024 | 512 | 线程数上限 8，留足余量 |
| `FILEBENCH_NFLOWOPS` | 16×1024 | 2×1024 | `webserver.f` 最宽，31 个 flowop |

效果（`sizeof` 探针实测）：**176.8 MB → 7.7 MB**，`memset` 钉死区
**40.0 MB → 0.6 MB**。语义不变，只是池上限变小；上游脚本一个字符没改。

### 4.5 无界顺序写 —— 打完 0004 后暴露的内核能力缺口

0004 修好之后真机复跑，9 个负载里 6 个稳定出数据，但 `smoke` /
`singlestreamwrite` / `webserver` 仍在开跑后 1.0–19.5 秒被 SIGSEGV 打死
（三个日志都已确认 `Allocated 8MB of shared memory`，即 0004 生效）。
这次不是 filebench 的固定开销，而是**两个事实叠加**：

**事实一：filebench 的顺序写 flowop 写到文件尾不绕回。**

| 函数 | 行为 |
|---|---|
| `flowoplib_read()` | 读到 EOF（`ret == 0`）时 `FB_LSEEK(fdesc, 0, SEEK_SET)` **绕回开头** |
| `flowoplib_write()` | 顺序分支只在当前 offset 调一次 `FB_WRITE()`，**没有任何绕回** |
| `flowoplib_filesetup()` | fd 只 open 一次并跨迭代复用，offset 单调前进 |
| `flowoplib_writewholefile()` | 同样从当前 offset 起写 `wss` 字节，也不绕回 |
| `flowoplib_appendfilerand()` | `lseek(SEEK_END)` + `write`，天然只往后长 |

`define file ... size=` 只决定 prealloc 的大小，**不是写入上界**；`reuse`
只是「别删了重建」，跟绕回无关。唯一有界的写模式是 `write ...,random`
（`FB_PWRITE` 落在 `wss` 内的随机 offset）——这正是 `randomwrite` 活着、
`singlestreamwrite` 必死的分界线。上游 `singlestreamwrite.f` 在 Linux 上
就是让文件一路涨过声明大小的，这是它的正常语义。

**事实二：X-Kernel 的页缓存只增不减。**

- `mm/pagecache` 的 `MappingPages` 只有 `entries` / `dirty_marks` /
  `writeback_marks` 三个索引，**没有 LRU、没有 evict、没有 shrinker**；
  workspace 里也没有 vmscan 类 crate。`mm/docs/linux-memory-model-reference.md`
  的兼容性矩阵把 `reclaim/swap/memcg/NUMA/THP` 列为 "Out of current core path"。
- 回写路径本身实现得很完整（`write_cache_pages` 批量合并、dirty/writeback
  双 tag、identity 复核、失败重标脏、hashed wait queue），但**触发者全是同步的**：
  `fsync` / `fdatasync` / `msync` / `sync` / `syncfs` / unmount / init 退出。
  **没有 flusher 后台线程，没有 dirty 比例阈值，没有 dirty throttling，没有
  OOM killer**。kext4 自己的注释也承认这点（`src/journal.rs`：
  "Until a kernel background worker is wired in, `syncfs`, KVFS unmount
  writeback, and journal-space pressure drive the queue."）。
- 内存不够时也不会「先回收再重试」：`Folio::new_zeroed()` 分配失败直接
  `map_err(|_| KError::NoMemory)?` 上抛；缺页路径归一化为
  `FaultOutcome::OutOfMemory`，最终给用户态发 SIGSEGV —— 这就是
  filebench 看到的 `Unexpected Process termination Code 11`。
- `sync_file_range` 是 `Ok(0)` no-op，`posix_fadvise` 基本没实现，所以
  用户态连主动丢缓存的手段都没有（fio 套的 README 也记了同一条）。

**两者叠加的必然后果**：写进页缓存的每个字节都永久占着物理内存直到文件被删，
所以**凡是「文件越长越大、且从不删除、也从不 fsync」的负载，在 1 GiB guest
里必然撑爆**。Linux 上同样三个负载可以无限跑下去。

两轮真机数据把这条曲线量出来了，可当作内核侧的量化证据：

| 轮次 | filebench shm | `webserver` 死亡时刻 |
|---|---|---|
| 首轮 | 177 MB | Running 后 14.4 s（`appendfilerand` 短写失败） |
| 第二轮 | 8 MB | Running 后 19.5 s（SIGSEGV） |

多腾出 169 MB → 多活 5.07 s，即日志追加速率 ≈ **33 MB/s**；反推 guest
可用页缓存预算 ≈ **650 MB**。`singlestreamwrite` 用 1 MiB iosize 顺序写，
死亡时刻是 Running 后 **1.01 s**，对应 ~1 GiB/s × 1 s ≈ 整个 guest 内存，
数量级完全吻合。

**本套件的处置（workload 层封顶，不动 filebench 源码）：**

| 负载 | 改法 | 内存上界 |
|---|---|---|
| `smoke.f` | 加 `flowop finishonbytes name=finish,value=64m`，累计写满即干净退出；**必须同时 `set mode quit firstdone`**（见下） | 64 MiB |
| `singlestreamwrite.f` | `define file` + `write` 改成 `createfile` → `writewholefile` → `closefile` → `deletefile` 循环；新文件 offset 为 0，写满 32 MiB 就删，页缓存随 inode 释放 | ~32 MiB |
| `webserver.f` | `run 30` → `run 8`（8 × 33 MB/s ≈ 264 MB，占 650 MB 预算 40%） | ~264 MB |

`finishonbytes` 单独一行是不够的。它到限之后返回 `FILEBENCH_NORSC`，而
`flowop.c` 怎么处理这个返回值取决于当前 run mode：

| run mode | `NORSC` 的后果 |
|---|---|
| `set mode quit firstdone` | `ABORT_RSRC`，正常收尾并打印统计 |
| `set mode quit alldone` | 不设 abort，同样正常收尾 |
| 默认（`timeout`） | 打 `WARNING! Run stopped early: flowop ... could not obtain a file` 并置 `ABORT_ERROR`；`stats_snap()` 见到 `ABORT_ERROR` 就打 `NO VALID RESULTS!` 直接 return，一行统计都不出 |

那句 `could not obtain a file` 是 `NORSC` 的通用文案，与文件无关，别顺着它查。
第三轮真机就是这样：封顶逻辑完全正确（64 MiB 在 0.12 s 内写完，≈530 MB/s
纯页缓存速度），只是模式没配对。

代价要说清楚：

- `smoke` 报出的 64.1 mb/s **严重偏低，不能当性能数字读**。原因是
  `parser_pause()` 用 `sleep(1)` 轮询 `shm_f_abort`：线程在 Running 后
  0.12 s 就到限退出了，主进程要等到下一次 1 秒轮询才发现，于是
  `stats_snap()` 的统计窗口被拉成整 1 秒。64 MiB ÷ 1 s = 64.1 mb/s，而真实
  写入速率是 64 MiB ÷ 0.12 s ≈ **530 mb/s**。smoke 的判据只有一条——
  有没有产出 `IO Summary`，数字本身无意义。
- `singlestreamwrite` 不再是纯粹的无界单流顺序写，IO Summary 的 ops/s 里
  混进了 create/close/delete，**看吞吐要认 Per-Operation Breakdown 里
  `wrtfile1` 的 mb/s**；
- `webserver` 的测量窗口从 29 s 缩到 7 s（filebench 的 ops/s 扣掉 1 s 预热），
  对每秒上万次读操作的负载仍够出稳定统计；
- 内核补上页缓存回收 + 后台回写之后，这三处应当改回上游形态
  （`singlestreamwrite` 用 `define file` + `write`，`webserver` 用 `run 60`，
  `smoke` 去掉 `finishonbytes` 和 `firstdone`）。

**这一条应当作为 X-Kernel 的正式发现记录**：长时间运行的写负载会单调耗尽
物理内存，缺页直接失败而不是回收重试。修复方向是三件套——LRU/shrinker
回收、后台 flusher 线程 + dirty 比例阈值、以及分配失败时的「回收后重试」路径。

## 5. 完整跑法

### 5.1 沙箱/宿主内（本目录）

```bash
# ① 构建（需要 aarch64-linux-musl-gcc 工具链；默认用仓库内 filebench-src/，
#    也可 FB_SRC= 或 FB_TARBALL= 指定别的来源）
./build-filebench.sh
# 产物：本目录 filebench-aarch64（ELF aarch64 静态，~330 KiB）；
#       构建中间产物在本目录 build/，全程不碰系统临时目录

# ② 注入 disk.img（自动先 e2fsck -fy 预检、自动备份 disk.img.bak-filebench）
./run-filebench-guest.sh inject
```

### 5.2 真实终端（沙箱做不了：看不到 /dev/kvm）

```bash
cd /home/tian/桌面/x-kernel
cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig
make run ACCEL=y
# 串口 shell 里：
sh /root/fbtest/drive.sh            # 全部 9 个负载，串行约 5 分钟
# 或只跑一部分：
sh /root/fbtest/drive.sh smoke
sh /root/fbtest/drive.sh fileserver varmail
# 跑完：
exit                                # init 退出会 sync 并断电
```

### 5.3 回到沙箱/宿主收结果

```bash
./run-filebench-guest.sh collect    # dump out-*.log → ../results/，打印 IO Summary 对照表
./run-filebench-guest.sh clean      # 重跑前清掉上一轮 out-*.log
```

## 6. 已验证 / 未验证

**沙箱内已验证（宿主 aarch64 + `ulimit -s 512`）：**

- 四个补丁干净应用，autoreconf/configure/make 全过，产出静态 aarch64 二进制；
- builtin cvar-gamma 生效（guest 日志实测 `No cvar directory; using builtin cvar-gamma`）；
- inject/collect/clean 全流程用真实 `disk.img` 跑通（debugfs 写入、mode 0100755、
  dump 回收、IO Summary 解析）。

**真机结果（QEMU guest，`-m 1g -smp 4 -accel kvm`）**，共四轮，第四轮
**9/9 全部产出 `IO Summary`，无一崩溃**。四轮都证明链路整体是通的——
`mmap(MAP_SHARED)` 共享内存、`sem_init(pshared=1)` 跨进程信号量、
fork+exec procflow、gamma cvar、kext4 的 create/delete/append/fsync
全部可用；差别在于失败面一轮比一轮小，失败原因换了三次性质：
固定开销 OOM（首轮）→ 无界顺序写耗尽页缓存（第二轮）→ run mode 配错
（第三轮）→ 全绿（第四轮）。

首轮（旧二进制，177 MB shm）：7/9 出数据，`smoke` 与 `webserver` 死于内存压力
（§4.4）。打完 0004 后的第二轮如下，shm 已降到 8 MB（三份日志都确认了
`Allocated 8MB of shared memory`）：

| 负载 | 第二轮 IO Summary | 判定 |
|---|---|---|
| `smoke` | 无 | **死**：Running 后 1.17 s SIGSEGV（§4.5，无界顺序写） |
| `fileserver` | 30511 ops，1016.8 ops/s，92/185 rd/wr，12.2 mb/s，7.830 ms/op | 可信，但比首轮 1378.9 ops/s **低 26%**（见下） |
| `varmail` | 13122 ops，437.2 ops/s，67/67 rd/wr，1.6 mb/s，9.125 ms/op | 可信（含 fsync，与首轮 440.8 基本一致） |
| `webserver` | 无 | **死**：Running 后 19.5 s SIGSEGV（§4.5，日志 append 无界） |
| `singlestreamwrite` | 无 | **死**：Running 后 1.01 s SIGSEGV（§4.5，1 MiB iosize 无界顺序写） |
| `singlestreamread` | 84237 ops，2807.7 ops/s，2722.6 mb/s，0.354 ms/op | 只反映页缓存带宽（见 §7） |
| `randomwrite` | 3111684 ops，103715.0 ops/s，810.3 mb/s，0.008 ms/op | 只反映页缓存带宽（见 §7） |
| `randomread` | 3910698 ops，130346.0 ops/s，1018.3 mb/s，0.006 ms/op | 只反映页缓存带宽（见 §7） |
| `createfiles` | 5994 ops，5992.9 ops/s，0/1997 rd/wr，31.2 mb/s，0.607 ms/op | **正常收尾**，非资源耗尽 |

三处澄清（首轮结论需要修正的）：

- `createfiles` 的 `Run took 1 seconds` 是 `set mode quit firstdone` 的正常
  行为——2000 个条目全建完就退出，ops/s 的统计窗口只有 1 秒，不代表稳态
  吞吐。首轮判它"资源耗尽"是误读。
- 首轮 `webserver` 报的 `Failed to write 14822 bytes on fd 9: No error
  information`（短写 + `errno == 0`）不是独立的 kext4 缺陷，而是同一条内存
  耗尽链路的早期形态：`kvfs::address_space::filemap::perform_write` 的
  `write_prefix_or_error` 在某页 `write_begin` 失败时返回短计数，filebench
  不容忍部分写就直接放弃整轮。内存压力解除后这个形态消失。
- 首轮 `singlestreamwrite` 那份 437 ops / 249.8 mb/s 是崩溃前的残值，已作废。

`fileserver` 第二轮那次 1016.8 ops/s **已定性为运行间波动，不是系统性退化**。
三个可用样本：首轮 1378.9、第二轮 1016.8、第四轮 1221.9，均值 ~1206、
离散约 ±15%。波动来源看 Per-Operation Breakdown 就清楚——第四轮
`deletefile1` 34.175 ms/op 但最大 **178.573 ms**、`createfile1` 6.913 ms/op
最大 103.646 ms、三个 `closefile` 的最大值都在 66 ms 上下：元数据操作的
长尾比中位数高一到两个数量级，几次坏运气就能把 30 秒窗口的 ops/s 拉低
两三成。

这条长尾本身值得单独记一笔，它和 §4.5 是同一个根因：内核没有后台回写
线程，任何撞上「日志空间不够 / 脏页必须先落盘」的元数据操作只能同步等在
那里。Linux 上这些活由 flusher 提前干掉了，所以尾延迟小得多。这也解释了
为什么 `deletefile` 是 `singlestreamwrite` 循环里最贵的一步（32.8 ms/op，
长尾 150.8 ms）——释放 32 MiB extent 要等日志提交。

第三轮只复跑了改过的三个负载（`drive.sh smoke singlestreamwrite webserver`），
**§4.5 的有界化改法本身是对的**——两个此前必死的负载跑满了全程，没有一个
SIGSEGV：

| 负载 | 第三轮结果 | 判定 |
|---|---|---|
| `smoke` | 无 | **失败但换了原因**：64 MiB 在 Running 后 0.12 s 写完，`finishonbytes` 正常到限返回 `NORSC`，可默认 `timeout` 模式把它判成 `ABORT_ERROR` → `NO VALID RESULTS!`。已补 `set mode quit firstdone`，见 §4.5 的 run mode 表 |
| `singlestreamwrite` | IO Summary 1469 ops，49.0 ops/s，**391.4 mb/s**；`wrtfile1` 367 ops，53.353 ms/op [52.2–70.7 ms] | **通过**，跑满 30 s。367 次「建→写满 32 MiB→删」循环全程内存恒定，证明 create/delete 循环确实能让页缓存回落 |
| `webserver` | IO Summary 907797 ops，113411.2 ops/s，36584/3659 rd/wr，**595.1 mb/s**，0.064 ms/op | **通过**，跑满 8 s。8 个 `openfile/readfile/closefile` 线程各 ~3659 ops/s、各 ~56.7 mb/s，加上 `appendfilerand` 的日志写，无一失败 |

两点值得记下来：

- `singlestreamwrite` 的 391.4 mb/s 与 fio 套的无 fsync 顺序写（83–350 MiB/s）
  落在同一区间，说明改成 create/delete 循环之后测的仍然是有意义的顺序写
  吞吐，没有被元数据开销拖垮（`createfile1` 0.444 ms/op、`closefile1`
  0.010 ms/op，相对 `wrtfile1` 的 53.4 ms/op 可忽略）。`deletefile1`
  27.720 ms/op [24.97–138.46 ms] 是这个循环里最贵的一步，也是唯一有长尾的
  一步——kext4 释放 32 MiB extent + 日志提交的代价。
- `webserver` 的 113411 ops/s 是**页缓存命中**的结果（200×16k = 3.2 MiB
  文件集常驻内存，见 §7），不要当成磁盘读能力。

**第四轮（全量 9 个负载，当前基线）**：补上 `set mode quit firstdone` 之后
`smoke` 也出了统计，9/9 全绿，日志里没有一条 `WARNING! Run stopped early` /
`Unexpected Process termination` / `NO VALID RESULTS!`。

| 负载 | IO Summary | 关键 Per-Operation |
|---|---|---|
| `smoke` | 1026 ops，1025.9 ops/s，0/1026 rd/wr，64.1 mb/s，0.112 ms/op | 数字不可读，见 §4.5（窗口被 `sleep(1)` 轮询拉成 1 s，真实 ~530 mb/s） |
| `fileserver` | 36664 ops，**1221.9 ops/s**，111/222 rd/wr，14.6 mb/s，6.515 ms/op | `deletefile1` 34.175 ms/op [3.0–178.6]、`wrtfile1` 9.229 ms/op、`createfile1` 6.913 ms/op |
| `varmail` | 14171 ops，**472.2 ops/s**，73/73 rd/wr，1.6 mb/s，8.446 ms/op | fsync 密集路径，四轮 440.8 / 437.2 / — / 472.2，最稳的一个 |
| `webserver` | 915632 ops，**114420.6 ops/s**，36909/3692 rd/wr，600.6 mb/s，0.064 ms/op | 8 组 open/read/close 各 ~3690 ops/s，全命中页缓存 |
| `singlestreamwrite` | 1365 ops，45.5 ops/s，**363.7 mb/s**，21.959 ms/op | `wrtfile1` 341 ops，54.660 ms/op [52.7–76.1]；`deletefile1` 32.769 ms/op [23.7–150.8] |
| `singlestreamread` | 82425 ops，2747.3 ops/s，**2664.0 mb/s**，0.362 ms/op | 页缓存带宽 |
| `randomwrite` | 3131183 ops，104363.2 ops/s，**815.3 mb/s**，0.008 ms/op | 页缓存带宽 |
| `randomread` | 3934213 ops，131131.1 ops/s，**1024.5 mb/s**，0.006 ms/op | 页缓存带宽 |
| `createfiles` | 5994 ops，5992.9 ops/s，0/1997 rd/wr，31.2 mb/s，0.605 ms/op | `firstdone` 正常收尾，窗口仅 1 s |

跨轮次的一致性：`singlestreamread` / `randomread` / `randomwrite` /
`createfiles` / `varmail` 四轮的波动都在 ±8% 以内，`singlestreamwrite`
两轮 391.4 → 363.7 mb/s（−7%，落在 `deletefile` 长尾的抖动范围里）。
只有 `fileserver` 的 ±15% 明显偏大，原因见上。

**已修（按发现顺序）：**

- 补丁 0004：shm 176.8 MB → 7.7 MB，`memset` 钉死区 40.0 MB → 0.6 MB；
  **第二轮真机已验证生效**。
- `drive.sh`：**不再相信 filebench 的退出码**。子进程被信号打死、打印
  `NO VALID RESULTS!` 之后退出码依然是 0，首轮就是这样把 smoke 的失败
  报成了 `rc=0`。改为以日志里是否出现 `IO Summary` 判定，输出
  `FB_DONE <name> rc=<n> OK|NO_RESULT`；**第二轮已验证生效**（三个失败
  都如实报了 `NO_RESULT`）。
- `smoke.f` / `singlestreamwrite.f` / `webserver.f` 三处有界化改法（§4.5
  的处置表）：给无界累计写入封顶。**第三轮已验证**——`singlestreamwrite`
  和 `webserver` 跑满全程出数据，`smoke` 的封顶逻辑也生效了（0.12 s 写满
  64 MiB），只是 run mode 没配对。
- `smoke.f` 补 `set mode quit firstdone`：`finishonbytes` 的 `NORSC` 在默认
  `timeout` 模式下会被判成 `ABORT_ERROR`，导致 `stats_snap()` 直接
  `NO VALID RESULTS!` 返回。**第四轮已验证**——`IO Summary: 1026 ops
  1025.860 ops/s 64.1mb/s` 正常产出（这个数字本身不要当性能读，原因见
  §4.5 的统计窗口说明）。

至此 9/9 全绿，没有待复验项。剩下两条是方向性记录，等内核补齐再动：

- `singlestreamwrite` / `webserver` / `smoke` 目前的有界写法是为了绕开
  「页缓存只增不减」，属于测试侧的权宜之计。内核补上回收 / 回写 /
  dirty 阈值之后，应当回滚成上游形态（去掉 `finishonbytes` 与
  `firstdone`），让顺序写负载重新变成有效的内存压力测试。
- `fileserver` 的元数据长尾（`deletefile1` 最大 178.573 ms）预期随后台
  回写的引入而收敛；在那之前它的 ops/s 只能看趋势，不能当稳定基线用。

**排障入口：** `smoke` 是第一道闸。串口里出现
`buddy.allocate_pages(...) failed` + `segfault ... outcome=OutOfMemory`
就是 §4.4/§4.5 那类内存不足——`outcome=OutOfMemory` 是缺页时页分配失败被
归一化的结果，等于「页缓存撑满且无回收」的直接证据，看到这行就说明是
内核能力缺口而不是 filebench 配置问题。`out-smoke.log` 里出现 `Unable to ...`
/ `Failed to ...` 则先对照 §4.2/§4.3 查 IPC 路径，再看 IO 路径。

另一个容易误判的信号：`WARNING! Run stopped early: flowop X-N could not
obtain a file` **不是文件问题**，它是 `FILEBENCH_NORSC` 在默认 `timeout`
模式下的通用文案——某个 flowop（`finishonbytes` / `finishonops` / 文件集
取不到条目）主动要求收工，而当前模式不认这种收工方式。解法是
`set mode quit firstdone`（或 `alldone`），详见 §4.5 的 run mode 表。

注意：内核串口的 `segfault ...` 行只打在 QEMU 终端上，**不会落进
`../results/` 的日志**（collect 只 dump filebench 自己的 stdout）。要留存
这类内核侧证据，得在跑的时候手动抄终端，或者给 QEMU 加 `-serial file:...`。

## 7. 已知取舍

- **不做宿主基线**：fio 套的宿主基线是为了定位「kext4 慢在哪一层」；
  filebench 的负载画像本身就是纵向对比（同一负载在不同实现/不同版本间的
  ops/s）。要横向参照物用 §8 的 Linux guest 对照组，不在宿主跑——宿主
  文件系统、页缓存规模和调度器都不是被测对象，混进来只会增加变量。
- **结果不压 CSV**：filebench 的 Per-Operation Breakdown 字段多且各负载
  flowop 集合不同，压成 CSV 反而丢信息；collect 直接回收完整日志并打印
  IO Summary 对照表。
- **线程数 ≤ 8**：X-Kernel SMP 配置与 musl 线程栈叠加下，大线程数收益
  未知、风险已知（每线程 128 KiB 栈），先保守。
- **三个流式/随机负载测的是页缓存，不是磁盘**：`singlestreamread` /
  `randomread` / `randomwrite` 的文件集只有 32 MiB，在 1 GiB guest 里全程
  驻留页缓存，且脚本无 `fsync`、`directio=0`。首轮 813–2489 mb/s 与
  fio 套的 13–61 MiB/s 并不矛盾——两者测的不是一回事。要看 kext4 的
  真实落盘能力，认 `varmail`（每迭代 2 次 fsync）和 `fileserver`
  （create/delete/append 混合）的数字。
- **共享内存后端文件在被测文件系统上**：上游硬编码
  `/tmp/filebench-shm-XXXXXX`，guest 里 `/tmp` 就是 kext4 根分区，等于
  filebench 自己的 shm 也在给被测文件系统加压。0004 把它缩到 7.7 MB 后
  这个干扰可忽略；若将来要放大规模，需要先给它换路径（改 `ipc.c` 的
  `shmpath`）而不是继续加大池子。

## 8. Linux 对照组

X-Kernel 的绝对数字（比如 `webserver` 11 万 ops/s）单独看说明不了什么，需要
同一台机器上的 Linux 做参照。做法与 `../fio/` 那套 Linux 基线一致：同一档 QEMU
配置、同一个 filebench 二进制、同一批 `.f`，只换内核。

### 8.1 可比性靠什么保证

| 维度 | 保证方式 |
|---|---|
| 工具版本 | 两边注入的是同一个 `filebench-aarch64`（aarch64 静态链接、不依赖 guest libc、331 KB，SHA-256 记进 `run-info.json`），不是"各编一份" |
| 负载定义 | `run-filebench-linux.py` 直接从 `workloads/*.f` 注入，不复制不改写；每个文件的 SHA-256 记进 `run-info.json` |
| 机器配置 | 复用 starry `linux-baseline` 的 aarch64 profile：`virt,gic-version=3` + `-m 1g` + `-smp 4` + `virtio-blk-pci`，与 §5.2 的 `make run` 对齐 |
| 加速方式 | **必须 KVM**。profile 默认 `tcg`，慢几十倍，runner 检测到非 KVM 直接拒绝启动（`--allow-tcg` 只能用来验流程，数字不可比） |
| 执行顺序 | `drive-linux.sh` 的 `PHASES` 与 `drive.sh` 完全一致，每轮同样清空数据目录，同样只认日志里有没有 `IO Summary` |
| guest 环境 | `drive-linux.sh` 开头打 `FB_ENV` 行（内核版本 / MemTotal / CPU 数 / 挂载参数），事后核对两边是否真的同档 |

### 8.2 组件与结果落点

- `drive-linux.sh`：`drive.sh` 的 Linux 版，注入到 `/root/fbtest/drive-linux.sh`。
  唯一差异是把每个 workload 的完整输出 `cat` 到串口——Linux 侧用的是跑完即删的
  rootfs 副本，结果全靠串口回收，不走 debugfs dump。
- `run-filebench-linux.py`：宿主侧 runner。借用
  `starry-test-harness/tests/linux-baseline/common.py` 的 `build_initramfs` /
  `inject_files` / `qemu_command`，**不改 starry 的 `suite.toml`**——这不是 CI
  基线用例，不该进那张表。

```
test/results/linux-66-filebench/aarch64/
├── serial.log                  # 完整串口记录
├── linux-filebench-<w>.log     # 按 FB_START/FB_DONE 切段出来的每个 workload 输出
├── comparison.txt              # 与 ../results/guest-filebench-*.log 的逐行对比表
└── run-info.json               # 输入指纹 + 实际 QEMU 命令行
```

### 8.3 跑法

```bash
# 干跑：只打印注入清单和 QEMU 命令行，不拷 rootfs、不启动 guest（沙箱内可用）
python3 run-filebench-linux.py --print-cmd

# 实际跑测（需要 /dev/kvm，必须在真实终端里执行）
LINUX_QEMU_ACCEL=kvm python3 run-filebench-linux.py

# 只跑其中几个
LINUX_QEMU_ACCEL=kvm python3 run-filebench-linux.py --workloads smoke fileserver

# 已经有 serial.log 了，只重算对比表
python3 run-filebench-linux.py --compare-only
```

可用环境变量：`LINUX_KERNEL`、`LINUX_ROOTFS`、`FB_BIN`、`LINUX_FILEBENCH_TIMEOUT`
（默认 2400 秒）、`HOSTFWD_PORT`。默认内核
`fs/filesystems/linux/linux-6.6/vmlinuz-6.6.142-0-virt`（Alpine linux-virt），
默认 rootfs `starry-test-harness/.cache/rootfs/rootfs-aarch64-xkernel-musl.img`。

### 8.4 只对照 `workloads/` 这一套，不对照上游原版

上游原版在现有 rootfs 上跑不出来，原因是磁盘容量而不是内核：rootfs 是 2 GiB
ext4、空余约 1.74 GiB，而原版 `singlestreamread` / `randomread` / `randomwrite`
都是 `set $filesize=5g` + `prealloc`，`singlestreamwrite` 更是没有 size 上限、
一路追加写到磁盘满（§4.5 事实一）。这四个会在 prealloc 阶段就 ENOSPC，拿不到
`IO Summary`，没有对照价值。

`workloads/` 这一套每轮最大占用 64 MiB（`smoke` 封顶），1.74 GiB 空余绰绰有余，
而且与 §6 第四轮 X-Kernel 基线是同一批文件，可以逐行对齐。

### 8.5 读对比表的注意事项

- `smoke` 一行两边都不可读：它的 mb/s 被 `parser_pause()` 的 `sleep(1)` 轮询
  拉平（§4.5），Linux 侧同样会被拉平，比值接近 1.00x 不代表性能相当。
- `singlestreamread` / `randomread` / `randomwrite` 三行比的是**页缓存带宽**，
  不是磁盘（§7）。Linux 有回收和 readahead，这三行最可能出现数量级差异，
  差异要归到页缓存策略而不是 kext4 的 IO 路径。
- 真正能说明 kext4 落盘能力的是 `varmail`（每迭代 2 次 fsync）和 `fileserver`
  （create/delete/append 混合），这两行的比值才是主要结论。
- `singlestreamwrite` 的 ops/s 里混了 create/close/delete（§4.5），比吞吐要认
  Per-Operation Breakdown 里 `wrtfile1` 的 mb/s。
- Linux 侧有后台 flusher，元数据操作的长尾预期明显小于 X-Kernel（§6 提到的
  `deletefile1` 最大 178.573 ms）。对比 `ms/op` 的最大值区间比对比均值更有信息量。
