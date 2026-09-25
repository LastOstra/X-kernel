# fio 性能实验：结果汇总与分析

本文件是两项 fio 测试的**唯一结果与分析出口**。方法与复现步骤在各自的 README 里：

- KExt4 guest vs 宿主 Linux ext4 基线：[`../fio/README.md`](../fio/README.md)
- Linux ext4 同 VM 对照（只换内核）：[`../../../linux/README.md`](../../../linux/README.md)

daily-v2 那一套作业还有**第二条执行路径**：`starry-test-harness`
（口径说明见 §1.5，四路交叉验证见 §2.12，产物索引见 §5.3）。

本目录下所有 `*.json` / `*.csv` / `*.console.log` 是原始证据，本文件里的每张表
都注明了数据源。

---

## 1. 口径说明（读任何数字前必看）

### 1.1 并发 / 串行 / 单作业是三种不同口径

作业文件的 `[global]` 都是 `ioengine=psync direct=0 thread=1 numjobs=1 size=8m`，
由此有两层语义：

- **单个作业节内部严格串行**：1 个线程、同步阻塞 IO、队列深度 = 1
  （`iodepth` 对 psync 无效）。
- **作业节之间默认并发**：fio 让一个 job 文件里所有 `[section]` 同时起跑，
  除非该节写了 `stonewall`。

于是有三种口径，**不能混着比**：

| 口径 | 作业文件 | 含义 |
|---|---|---|
| 并发 | `kext4-write.fio` / `kext4-nofsync.fio` / `kext4-read.fio` / `kext4-prepare.fio` | 5（或 4）个作业同时争抢，表里是**每作业**吞吐 |
| 串行 | `kext4-wserial.fio` / `kext4-nfserial.fio` | 每节带 `stonewall`，一个跑完再跑下一个，等价单流 |
| 单作业 | `kext4-wsolo.fio` | 只有一个 `seqwrite-4k` 节，零竞争锚点 |

「seqwrite-4k 2.28 MiB/s」这种数字的含义是**5 个带 fsync 的作业并发争抢时的
每作业吞吐**，不是单流写速度。

### 1.2 宿主直测 vs 同 VM 对照

两套环境的可信度完全不同：

- **宿主直测（⚠️ 仅作量级参考）**：x86_64 宿主、NVMe、宿主页缓存、原生 fio。
  与 KExt4 guest 之间隔着页缓存层数、virtio-blk、QEMU 后端、vCPU 调度、
  宿主 NVMe vs guest 虚拟盘、CPU 架构与内核版本一堆变量。所有 `host-*` 数字
  与 KExt4 的倍数**只能读作量级差，不能读作实现差距**。
- **同 VM 对照（可直接比）**：真 Linux 内核跑在同一台 QEMU/KVM、同一份
  `disk.img` 副本、同一个 aarch64 静态 fio-3.36、同一批 job 文件里，
  **唯一变量是内核**。所有 `linux-guest-*` 数字与 KExt4 的倍数可以直接读作
  实现差距。

下文表格中，宿主行一律标 ⚠️。

### 1.3 fio 计时量化上限

`size=8m` 的作业规模很小，单次运行 0.013~6.6 秒。吞吐是 `8 MiB ÷ runtime`
的整除结果，runtime 越短量化误差越大：

- Linux 侧反复出现的 `615.38` = 8 MiB / 0.013 s，已撞到 fio 计时精度上限，
  **只能当下界读，不能拿它和别人比大小**。
- Linux **串行**那 5 个作业 runtime 只有 70 / 35 / 32 / 38 / 54 ms，
  `250.00` 就是 8 MiB / 0.032 s。所以 Linux 串行列**只能读作「≥200 MiB/s 量级」**，
  不能拿 114.29 和 228.57 去比 4k 与 16k 谁快。
- KExt4 串行侧 runtime 是 146~2982 ms，量化误差可忽略，**那一列数字可信**。
- 因此 Linux/KExt4 的 2.40x ~ 5.00x 是**保守估计**（Linux 真实值只会更高）；
  `randwrite-4k` 的 55.3x 不受影响（2982 ms vs 54 ms，量级差远超计时精度）。

### 1.4 「聚合吞吐」是怎么算的，以及它的瑕疵

聚合吞吐 = 并发口径下 5 个作业各自吞吐的**列求和**，近似「设备在并发时的总吞吐」。
例如 KExt4 并发 `2.276 + 1.903 + 4.441 + 3.033 + 1.216 = 12.87`。

这个口径有两个瑕疵，读的时候要知道：

1. 分子是 5 种作业（4k/16k/64k/128k/随机）的混合，分母若用「单个 4k 作业的
   串行吞吐」，两边负载不同，比值不是严格同口径。
2. fio 各作业生命周期不同：快的作业几秒就结束，慢的（KExt4 的 `randwrite-4k`
   要跑 6.6 s）独自在尾部跑。把各作业的**全生命周期平均** bw 相加，会
   **高估**同时刻的真实总吞吐。KExt4 侧高估更严重，也就是说它的真实负扩展
   比 0.27x 还惨。

所以聚合数字适合当直观示意，**严谨证据请用 §2.7 的「同一作业并发 vs 串行」表**：
每行同名作业、同 bs、同 job 文件，只差并发/串行，没有求和也没有混合负载。

### 1.5 执行框架口径：自有框架 vs starry-test-harness

§2.11 的两份 CSV 是**本仓库自有测试框架**跑出来的。同一批 daily-v2 作业也可以由
`fs/filesystems/kext4/starry-test-harness` 跑（§2.12）。两者关系：

- **作业文件逐字节相同**：harness 的 `tests/daily/suite.toml` 提供
  `ext4-daily-v2.fio` / `ext4-daily-prepare.fio`，自有框架移植的就是它。
  两侧 `results.json` 的 `job_sha256=8b3a22b7…` / `prepare_sha256=3807c7ba…` 一致。
- **命令码相同**：Linux 与 X-Kernel 走的是**同一条** `fio_baseline`
  （`cd /root/fio && chmod +x fio run.sh && sh run.sh`），解析器同为
  `tests/fio/parse_daily.py`。harness 的 `tests/linux-baseline/suite.toml`
  只做「选哪些 case」，不重新定义命令或资产。
- **fio 二进制**：harness 两侧都是静态 `fio-3.38`（`fio_sha256=75b658bf…`）；
  自有框架用的是 `fio-3.36`。
- **单位不同**：harness 的 `results.json` 主指标是 **IOPS**，但每条 metric 同时带
  `bw_bytes`，除以 1048576 即得 MiB/s，可与 §2.11 直接对齐。

⚠️ **harness 跑 Linux 时 `accel` 默认是 `tcg`**
（`tests/linux-baseline/platforms.toml`），必须显式设 `LINUX_QEMU_ACCEL=kvm`，
否则慢约 25 倍（实测 score 11,350 vs 280,953），**那份数据不可用于对比**；
tcg 下 harness 还会主动丢弃 `-cpu host`。

---

## 2. 结果

单位一律 MiB/s（延迟另注）。

### 2.1 写侧带 fsync（`end_fsync=1`，并发口径）—— 差距最大

数据源：`linux-fio.csv` vs `guest-fio.csv`

| 作业 | Linux（同 VM） | KExt4 | Linux 快 |
|---|---:|---:|---:|
| seqwrite-4k | 67.23 | 2.28 | **29.5x** |
| seqwrite-16k | 64.52 | 1.90 | 33.9x |
| seqwrite-64k | 64.00 | 4.44 | 14.4x |
| seqwrite-128k | 64.52 | 3.03 | 21.3x |
| randwrite-4k | 65.57 | 1.22 | **53.9x** |

⚠️ 这里的 29.5x / 53.9x 是「单流慢」和「并发负扩展」两个问题**叠加**的结果，
拆开看见 §2.6 / §2.7。

### 2.2 写侧不带 fsync（`end_fsync=0`，并发口径）—— 差距收窄到 4~8x

数据源：`linux-fio.csv` vs `guest-fio.csv`

| 作业 | Linux（同 VM） | KExt4 | Linux 快 |
|---|---:|---:|---:|
| seqwrite-4k-nf | 380.95 | 83.33 | 4.6x |
| seqwrite-16k-nf | 470.59 | 115.94 | 4.1x |
| seqwrite-64k-nf | 615.38 | 83.33 | 7.4x |
| seqwrite-128k-nf | 533.33 | 111.11 | 4.8x |
| randwrite-4k-nf | 615.38 | 77.67 | 7.9x |

### 2.3 读侧（新开机、冷缓存，并发口径）

数据源：`linux-fio.csv` vs `guest-fio.csv`

| 作业 | Linux（同 VM） | KExt4 | Linux 快 |
|---|---:|---:|---:|
| seqread-4k | 285.71 | 16.49 | 17.3x |
| seqread-16k | 320.00 | 31.13 | 10.3x |
| seqread-64k | 285.71 | 51.95 | 5.5x |
| seqread-128k | 307.69 | 61.07 | 5.0x |
| randread-4k | 266.67 | 16.43 | 16.2x |

### 2.4 裸块设备读（`/dev/vda`，绕过文件系统）

数据源：`linux-guest-blkdev.json` vs `guest-blkdev.json`

| 作业 | Linux（同 VM） | KExt4 | 比值 |
|---|---:|---:|---:|
| blkread-4k | 615.38 | 13.29 | 46.3x |
| blkread-16k | 615.38 | 13.77 | 44.7x |
| blkread-128k | 615.38 | 14.52 | 42.4x |
| blkrandread-4k | 470.59 | 12.72 | 37.0x |

⚠️ **这张表的比值不能读作「块层差距」**，两边量的根本不是同一件事，见 §3.2。
两个致命口径问题：

- **Linux 列全是 615.38 = 8 MiB / 0.013 s，是计时量化下限（§1.3），不是设备带宽。**
  其延迟分布证明这些 IO 绝大多数是页缓存命中：`blkread-4k` 的 lat p50 = 0.001 ms、
  p99 = 0.006 ms，只有 max 3.895 ms。4 个作业读的是**同一段** 8 MiB
  （`offset=1024m` + `invalidate=0`），Linux 的 bdev 页缓存让第二个作业起就近乎免费。
- **KExt4 列是真实的设备 IO**，因为它对 `/dev/vda` 根本没有页缓存可命中。

真正有信息量的是 KExt4 自己的**延迟形状**（同 VM、同设备、同作业文件）：

| KExt4 | 4k | 16k | 128k |
|---|---:|---:|---:|
| blkdev lat mean | 0.292 ms | 1.132 ms | 8.578 ms |
| blkdev bw | 13.29 | 13.77 | 14.52 |
| fs read lat mean（§2.3） | 0.235 ms | 0.494 ms | 2.018 ms |
| fs read bw（§2.3） | 16.49 | 31.13 | 61.07 |

blkdev 的**吞吐与 bs 几乎无关（13.29 → 14.52），延迟严格正比于 bs**
（0.292 → 1.132 → 8.578，约 1 : 3.9 : 29.4 ≈ 4k : 16k : 128k）。
拟合为「固定开销 ≈ 0.02 ms + 恒定速率 14.6 MiB/s」，128 KiB = 32 × 0.268 ms
= 8.58 ms，与实测 8.578 ms 吻合。而 fs 读是「固定开销 ≈ 0.2 ms + 速率 ≈ 61 MiB/s」，
bs 越大摊得越薄。

**同一个 virtio-blk 设备、同一份镜像上，走文件系统能到 61.07 MiB/s、走裸设备只有
14.52 MiB/s** —— 所以设备本身不是 14 MiB/s 的瓶颈，瓶颈在裸设备这条路径上。
机制见 §3.2。

### 2.5 prepare（1 MiB 大块顺序写）—— KExt4 反超

数据源：`linux-fio.csv` vs `guest-fio.csv`

| 作业 | Linux（同 VM） | KExt4 | KExt4 快 |
|---|---:|---:|---:|
| prepare-4k | 129.03 | 347.83 | **2.70x** |
| prepare-16k | 150.94 | 266.67 | 1.77x |
| prepare-64k | 145.45 | 296.30 | 2.04x |
| prepare-128k | 133.33 | 266.67 | 2.00x |

### 2.6 串行 / 单作业 A/B（同 VM 实测）

数据源：`linux-fio-serial.csv` + `linux-guest-{wserial,wsolo}.json`（Linux）vs
`guest-wserial2.json`（KExt4 Run A）+ `guest-wsolo.json`（KExt4 单作业）

| 作业 | KExt4 串行 | Linux 串行 | Linux 快 | KExt4 单作业 | Linux 单作业 | Linux 快 |
|---|---:|---:|---:|---:|---:|---:|
| seqwrite-4k | 47.62 | 114.29 | 2.40x | 40.61 | 210.53 | **5.18x** |
| seqwrite-16k | 50.31 | 228.57 | 4.54x | — | — | — |
| seqwrite-64k | 50.00 | 250.00 | 5.00x | — | — | — |
| seqwrite-128k | 54.79 | 210.53 | 3.84x | — | — | — |
| randwrite-4k | **2.68** | 148.15 | **55.3x** | — | — | — |

KExt4 串行的三次开机复现（`guest-wserial-run1.json` / `guest-wserial2.json` /
`guest-wserial3.json`）：

| 作业 | Run 1 | Run A | Run B |
|---|---:|---:|---:|
| seqwrite-4k | 14.84 | 47.62 | 50.96 |
| seqwrite-16k | 61.07 | 50.31 | 58.82 |
| seqwrite-64k | 55.94 | 50.00 | 59.26 |
| seqwrite-128k | 52.63 | 54.79 | 50.63 |
| randwrite-4k | **2.89** | **2.68** | **2.69** |

Run 1 的 `seqwrite-4k` 是 14.84（明显低于另两次），其余两次 47.62 / 50.96 一致；
`randwrite-4k` 三次都钉在 2.7~2.9，**稳定复现，不是抖动**。

### 2.7 同一作业的并发惩罚（同口径，最干净的证据）

数据源：§2.1（并发）与 §2.6（串行），同名作业相除。

| 作业 | KExt4 串行→并发 | 惩罚 | Linux 串行→并发 | 惩罚 |
|---|---|---:|---|---:|
| seqwrite-4k | 47.62 → 2.28 | **20.9x** | 114.29 → 67.23 | 1.70x |
| seqwrite-16k | 50.31 → 1.90 | **26.4x** | 228.57 → 64.52 | 3.54x |
| seqwrite-64k | 50.00 → 4.44 | **11.3x** | 250.00 → 64.00 | 3.91x |
| seqwrite-128k | 54.79 → 3.03 | **18.1x** | 210.53 → 64.52 | 3.26x |
| randwrite-4k | 2.68 → 1.22 | 2.2x | 148.15 → 65.57 | 2.26x |

两点值得注意：

- KExt4 的顺序写家族并发惩罚 11~26x，Linux 只有 1.7~3.9x。
- Linux 并发时 5 个作业**齐刷刷收敛到 64~67**（聚合 ≈ 平分），是典型的
  **带宽共享**；KExt4 并发聚合 12.87 远低于它自己的单流 47.62，卡的不是带宽。
- `randwrite-4k` 两边惩罚都只有 2.2x —— 它串行时就已经很慢，没有可再损失的东西。

### 2.8 聚合吞吐（口径瑕疵见 §1.4）

| | 并发聚合（5 作业列求和） | 单流（串行 seqwrite-4k） | 并发相对单流 |
|---|---:|---:|---:|
| KExt4 | **12.87** | 47.62 | **0.27x（负扩展）** |
| Linux ext4 | **325.83** | 114.29 | **2.85x** |

直观读法：KExt4 开 5 个作业，设备总吞吐反而掉到自己单流的四分之一；
Linux 开 5 个作业，总吞吐是单流的近 3 倍。**但严谨结论请以 §2.7 为准。**

### 2.9 `seqwrite-4k` 的延迟分布

数据源：各 JSON 的 `write.clat_ns.percentile` 与 `sync.total_lat_ns`

| 口径 | MiB/s | write p50 | write max | fsync p50 | fsync max |
|---|---:|---:|---:|---:|---:|
| KExt4 并发 5 作业 | 2.28 | 0.077 ms | **621.63 ms** | 145.75 ms | 811.04 ms |
| KExt4 串行 Run A | 47.62 | 0.015 ms | 0.514 ms | 19.01 ms | 26.86 ms |
| KExt4 串行 Run B | 50.96 | 0.015 ms | 0.070 ms | 17.96 ms | 22.16 ms |
| KExt4 单作业 | 40.61 | 0.015 ms | 0.507 ms | 22.41 ms | 29.82 ms |
| Linux 并发 5 作业 | 67.23 | 0.002 ms | 2.597 ms | 13.57 ms | 28.65 ms |
| Linux 串行 | 114.29 | 0.002 ms | 0.259 ms | 9.37 ms | 10.50 ms |
| Linux 单作业 | 210.53 | 0.002 ms | 0.024 ms | **4.42 ms** | 7.36 ms |

并发时 `write max` 621.63 ms vs 串行 0.51 ms，差 3 个数量级——**这不是 IO 慢，
是等锁**。

### 2.10 宿主直测基线（⚠️ 全部仅作量级参考）

数据源：`host-fio.csv`（并发）、`host-fio-serial.csv`（串行）

| 口径 | seqwrite-4k | seqwrite-16k | seqwrite-64k | seqwrite-128k | randwrite-4k |
|---|---:|---:|---:|---:|---:|
| Linux 宿主 并发 ⚠️ | 205.13 | 235.29 | 258.06 | 242.42 | 177.78 |
| Linux 宿主 串行 ⚠️ | 285.71 | — | — | — | — |
| Linux 宿主 单作业 ⚠️ | 296.30 | — | — | — | — |

`seqwrite-4k` 延迟（宿主）：并发 write max 0.101 ms / fsync p50 4.4 ms；
串行 0.066 ms / 2.2 ms；单作业 0.050 ms / 2.1 ms。

其它宿主并发数字：`seqwrite-4k-nf` 800.00、`seqwrite-64k-nf` 4000.00、
`randwrite-4k-nf` 800.00、`prepare-4k` 2000.00、`seqread-4k` 1600.00、
`seqread-128k` 4000.00、`randread-4k` 2000.00。这些与 KExt4 相除得到的
58x ~ 146x（见早期版本）**已废弃**，不要引用——环境不可比（§1.2）。

### 2.11 daily-v2 暖缓存口径（第四种口径，独立于 §2.1~§2.10）

数据源：`guest-fio-daily.csv` / `linux-fio-daily.csv`，原始 JSON 为
`guest-dailyv2.json` / `linux-guest-dailyv2.json`

作业文件移植自 `starry-test-harness/tests/fio/jobs/ext4-daily-v2.fio`
（参数逐字节一致，见 [`../fio/README.md`](../fio/README.md) §6.E）。这套口径与
前三套都不同，**不能与 §2.1~§2.7 的任何数字并排比大小**：

- **暖缓存**：每个读作业带 `pre_read=1`，开跑前把 32 MiB 文件完整读进页缓存，
  计时段全在内存里跑；写作业不逐次刷盘，只在作业尾部 `end_fsync=1` 落盘。
- **`time_based=1 runtime=30`**：每作业固定跑 30 秒，吞吐是 30 秒内的平均值，
  没有 §1.3 的小样本量化问题。
- `mixed-rw-70-j4` 是 **4 线程聚合**（`numjobs=4` + `group_reporting=1`），
  吞吐是 4 线程之和，只能和自己比并发惩罚，不能和单线程作业比。

**吞吐（MiB/s）：**

| 作业 | Linux（同 VM） | KExt4 | Linux 快 |
|---|---:|---:|---:|
| seq-read-4k | 4745.0 | 1191.2 | 3.98x |
| seq-read-128k | 15252.8 | 2062.1 | 7.40x |
| rand-read-4k | 3314.2 | 1077.6 | 3.08x |
| seq-write-4k | 1871.5 | 799.1 | 2.34x |
| seq-write-128k | 13367.6 | 2129.8 | 6.28x |
| rand-write-4k | 1390.5 | 772.6 | 1.80x |
| mixed-rw-70 读 | 1533.0 | 662.8 | 2.31x |
| mixed-rw-70 写 | 657.5 | 284.6 | 2.31x |
| fsync-every-write | 2.04 | 0.93 | 2.18x |
| fsync-every-64 | 85.56 | 3.05 | **28.0x** |
| mixed-rw-70-j4 读（4 线程聚合） | 5271.0 | 1007.4 | 5.23x |
| mixed-rw-70-j4 写（4 线程聚合） | 2258.3 | 431.4 | 5.23x |

**fsync 延迟（`sync.lat_ns`，两种病形）：**

| 作业 | KExt4 fsync p50 / max / 次数 | Linux fsync p50 / max / 次数 |
|---|---|---|
| fsync-every-write | 3.65 ms / 11.55 ms / 7177 | 1.09 ms / **507.42 ms** / 15639 |
| fsync-every-64 | **82.31 ms** / 108.80 ms / 367 | 2.83 ms / 15.00 ms / 10268 |

三个要点：

1. **`fsync-every-64` 的 28.0x 是全场最大差距**，也是瓶颈一（§3.3）在全新
   口径下的独立复现：KExt4 每次落盘 p50 82 ms，Linux 只要 2.8 ms。
2. **`fsync-every-write` 两边差距收窄到 2.2x**，且病形相反：KExt4 是「均匀地慢」
   （max 只有 11.5 ms），Linux 是「平时快、偶尔大停顿」（p50 1.09 ms 但 max
   507 ms，日志提交停顿）。每写必 fsync 时，落盘约束压平了软件效率差异。
3. **并发再放大**：单线程混合读写差 2.31x，4 线程（j4）差 5.23x——上并发差距
   翻倍以上，与瓶颈二（§3.4 挂载点写锁）的预测一致。

### 2.12 harness 双框架四路交叉验证（daily-v2，KVM 同口径）

四份数据 = 两个执行框架 × 两个内核，全部在同一台宿主的 QEMU aarch64/KVM 虚机内：

| 编号 | 框架 | 内核 | fio | 数据源 |
|---|---|---|---|---|
| ① | 自有 | X-Kernel | 3.36 | `guest-fio-daily.csv`（= §2.11 的 KExt4 列） |
| ② | 自有 | Linux 7.3.0-rc3 | 3.36 | `linux-fio-daily.csv`（= §2.11 的 Linux 列） |
| ③ | harness | X-Kernel 10.0.0 | 3.38 | `../../starry-test-harness/logs/daily/20261009-160143/artifacts/fio-ext4-baseline/results.json` |
| ④ | harness | Linux 7.3.0-rc3 | 3.38 | `../../starry-test-harness/daily-linux-baselines/linux/fio-ext4-baseline/aarch64/results.json` |

**③④ 是本文件所有对比中口径最严的一对**，逐项核对一致：
`machine=virt,gic-version=3` / `cpu=host` / `accel=kvm` / `memory=1g` / `smp=4` /
`virtio_bus=pci` / `fio-3.38` / `rootfs_sha256=f20f7b41…` / 同 job 文件 /
同命令码 / 同解析器 → **唯一变量是内核**。
（③ 的 QEMU 参数取自该轮 case 日志里的 qemu 命令行与
`QEMU acceleration: kvm (auto-selected; /dev/kvm is usable)`；
④ 取自 `baseline_source.profile`。）
下面的内核结论一律以 ③④ 为准。

**吞吐四路对照（MiB/s；③④ 由 `bw_bytes / 1048576` 换算）：**

| 作业 | ①自有 XK | ③harness XK | XK 跨框架 | ②自有 LX | ④harness LX | LX 跨框架 | ①/② | **③/④** |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| seq-read-4k | 1191.18 | 1184.89 | 0.99x | 4744.97 | 4587.72 | 0.97x | 0.251 | **0.258** |
| seq-write-4k | 799.15 | 971.21 | 1.22x | 1871.51 | 3049.95 | **1.63x** | 0.427 | **0.318** |
| seq-read-128k | 2062.11 | 2246.20 | 1.09x | 15252.76 | 14680.48 | 0.96x | 0.135 | **0.153** |
| seq-write-128k | 2129.76 | 2376.32 | 1.12x | 13367.64 | 15368.83 | 1.15x | 0.159 | **0.155** |
| rand-read-4k | 1077.61 | 1097.47 | 1.02x | 3314.21 | 3134.60 | 0.95x | 0.325 | **0.350** |
| rand-write-4k | 772.58 | 920.71 | 1.19x | 1390.48 | 2685.10 | **1.93x** | 0.556 | **0.343** |
| mixed-rw-70 读 | 662.84 | 706.30 | 1.07x | 1532.96 | 1942.72 | 1.27x | 0.432 | **0.364** |
| mixed-rw-70 写 | 284.62 | 302.65 | 1.06x | 657.54 | 832.43 | 1.27x | 0.433 | **0.364** |
| fsync-every-write | 0.93 | 1.00 | 1.07x | 2.04 | 2.77 | 1.36x | 0.459 | **0.363** |
| fsync-every-64 | 3.05 | 3.37 | 1.10x | 85.56 | 91.10 | 1.06x | 0.036 | **0.037** |
| j4 读（4 线程聚合） | 1007.45 | 1026.77 | 1.02x | 5271.00 | 5304.28 | 1.01x | 0.191 | **0.194** |
| j4 写（4 线程聚合） | 431.44 | 440.41 | 1.02x | 2258.26 | 2273.91 | 1.01x | 0.191 | **0.194** |

（`XK 跨框架` = ③/①，`LX 跨框架` = ④/②，衡量两个框架测同一内核是否一致；
最后两列是内核比值 XK/LX，越小代表 X-Kernel 越慢。）

**IOPS 与延迟（只有 harness 有，③ vs ④）：**

| 作业 | ③XK IOPS | ④LX IOPS | LX/XK | ③XK P99 | ④LX P99 |
|---|---:|---:|---:|---:|---:|
| seq-read-4k | 303,331 | 1,174,456 | 3.87x | 3.504 us | 0.900 us |
| seq-write-4k | 248,629 | 780,787 | 3.14x | 4.192 us | 1.528 us |
| seq-read-128k | 17,970 | 117,444 | **6.54x** | 67.07 us | 10.56 us |
| seq-write-128k | 19,011 | 122,951 | **6.47x** | 64.26 us | 10.56 us |
| rand-read-4k | 280,953 | 802,457 | 2.86x | 3.792 us | 1.320 us |
| rand-write-4k | 235,702 | 687,385 | 2.92x | 4.448 us | 1.688 us |
| mixed-rw-70 读 | 180,812 | 497,336 | 2.75x | 3.856 us | 1.416 us |
| mixed-rw-70 写 | 77,478 | 213,102 | 2.75x | 4.448 us | 2.128 us |
| fsync-every-write | 257 | 708 | 2.76x | 28.54 us | 23.17 us |
| fsync-every-64 | 862 | 23,322 | **27.05x** | 20.61 us | 13.38 us |
| j4 读 | 262,854 | 1,357,895 | 5.17x | 10.94 us | 1.736 us |
| j4 写 | 112,746 | 582,120 | 5.16x | **120.32 us** | 6.240 us |

harness 的 `score`（rand-read-4k IOPS）：③ **280,953.1** vs ④ **802,457.3**。

**fsync 平均延迟（`lat_avg_us`，越低越好）：**

| 作业 | ③X-Kernel | ④Linux | XK/LX |
|---|---:|---:|---:|
| fsync-every-write/sync | 3,873.6 us | 1,400.1 us | 2.77x |
| fsync-every-64/sync | **73,764.8 us** | 2,564.1 us | **28.77x** |

（§2.11 给的是 p50/max，这里给的是 avg，两套数字互相印证：自有框架
`fsync=64` p50 82.31 ms ↔ harness avg 73.76 ms；Linux p50 2.83 ms ↔ avg 2.56 ms。）

**四个要点：**

1. **两个框架互相印证，数据可信。** X-Kernel 侧跨框架一致性 0.99~1.22x，
   绝大多数在 ±10% 内；fio 3.36→3.38 没有造成实质差异。
   **§2.11 基于自有框架得出的结论不需要推翻。**
2. **但 Linux 侧跨框架不稳**：`rand-write-4k` 1.93x、`seq-write-4k` 1.63x。
   原因不是框架有问题，而是 Linux 的 buffered write 全落页缓存，成绩取决于
   回写时机，本身 run-to-run 抖动就大；X-Kernel 因为慢得「确定」反而稳。
   → **涉及 Linux 写侧的比值只能取同一对（③/④ 或 ①/②），不能跨框架混用。**
3. **`fsync=64` 的 27~29x 是全场最大差距，且已被独立复现**（§2.11 的 28.0x
   不再是孤证）。拆解见 §3.9(1)。
4. **数据面差距读写对称**，且随块大小放大。这两条修正了此前的表述，见 §3.9(2)(3)。

---

## 3. 分析结论

### 3.1 KExt4 端到端确实慢，不是测试方法的假象

走完整 syscall 路径、同 VM 只换内核之后，仍比真 Linux ext4 慢一到两个数量级。

### 3.2 裸块设备读慢的原因是「bdev 读路径缺页缓存与预读」，不是块层带宽

⚠️ **这一条推翻了早期版本的「第一瓶颈：块设备层 / 页缓存回写（46.3x 实锤）」。**
早期把 §2.4 的 46.3x 当成「块层天花板」，那是错的：Linux 那列 615.38 是
页缓存命中 + 计时量化下限，不是设备带宽（§2.4）。

真实机制（已定位到代码，三条叠加）：

1. **`/dev/vda` 在 X-Kernel 里没有页缓存、没有预读。** 块设备 special inode 一律
   用 `empty_address_space_operations`
   （[`inode.rs`](../../../../fs/kvfs/src/node/inode.rs) `init_special_inode`），
   其 `read_folio` 直接返回 `InvalidInput`，`readahead` 是空的默认实现；devfs 侧
   还给节点打了 `NON_CACHEABLE`。Linux 的 `/dev/vda` 读是走 bdev address_space +
   readahead 的，所以能缓存、能在多个读者之间共享。**这是两边能力上的真实差距，
   但它属于「bdev 读路径没实现缓存」，不属于「块层慢」。**
2. **每次 `read(2)` 被硬切成 4 KiB 串行下发。** `DefaultBlkdevFileOperations`
   没有实现 `read_iter`，于是落到 VFS 的默认实现
   （[`file.rs`](../../../../fs/kvfs/src/file.rs) 里那个 `[0u8; PAGE_SIZE_4K]`
   栈缓冲循环）。所以 128 KiB 的裸设备读 = **32 次串行 4 KiB 请求**，每次还要多一趟
   用户/内核缓冲拷贝。这正好解释 §2.4 的形状：吞吐与 bs 无关、延迟正比于 bs。
3. **设备级串行化。** virtio-blk 的设备状态是 `SpinNoIrq<BlockState>`，
   在持锁状态下同步 `read_blocks()`（[`blk.rs`](../../../../drivers/devices/virtio/src/blk.rs)），
   整个设备同一时刻只允许一个调用者进入；`try_submit` 还是严格 FIFO 队首准入。
   4 个 blkdev 作业并发时在设备锁上排队，谁也快不了。

**反证「块层不是瓶颈」**：同一个 virtio-blk、同一份镜像，kext4 普通文件读在
bs=128k 时能到 **61.07 MiB/s**（单个 128 KiB 同步 virtio 请求约 2 ms 完成），
而裸设备读只有 **14.52 MiB/s**。文件路径之所以快，是因为它有同步预读
（窗口上限 `MAX_READAHEAD_BYTES = 128 KiB`）并按连续 extent 合并成**一次**
`read_blocks`；裸设备路径这两样都没有。

因此准确表述是：

- **设备与块层能跑到 ≥61 MiB/s（单流、大请求）**，14 MiB/s 不是它们的天花板；
- 裸设备读的 4x 劣势来自 **bdev 文件读路径**（无缓存 + 无预读 + 4 KiB 切分 + 设备锁串行）；
- 46.3x 这个比值只能读作「**X-Kernel 没有 bdev 页缓存，Linux 有**」，
  不能读作块层带宽差距，也不能当作「文件系统层再怎么优化都突破不了的天花板」。

⚠️ 同时这条也**不能**推成「ext4 元数据逻辑没问题」——见 §3.5，
随机写的块分配路径确实是一个 ext4 层的独立缺陷。

### 3.3 瓶颈一：fsync / 回写路径

两个独立证据：

- 去掉 fsync 后差距从 29.5x 收窄到 4.6x（§2.1 vs §2.2），说明开销集中在
  刷盘路径而非 `write()` 本身。
- **零竞争下**（单作业，排除锁）KExt4 的 fsync p50 是 22.41 ms、Linux 是
  4.42 ms（**5.07x**），与单流吞吐比 5.18x 基本重合；而 `write()` 两边都是
  微秒级（0.015 vs 0.002 ms）。

**单流慢的不是写，是刷。** 单流真实差距 **5.18x**（40.61 vs 210.53，同 VM）。

这条结论后来在完全独立的口径上又复现了一次：daily-v2 的 `fsync-every-64`
（暖缓存 + `fsync=64`）差距 28.0x，KExt4 fsync p50 82 ms vs Linux 2.8 ms
（§2.11）；harness 框架再独立复现一次 28.77x（§2.12）。
**并已拆解到每页成本：X-Kernel ~1.11 ms / 4 KiB 页 vs Linux ~0.018 ms，60x，
且脏页攒到 64 个也完全不摊薄 → §3.9(1)。这指明修复方向是 writepages 的
批量提交 / 请求合并，而不是 fsync 入口。**

### 3.4 瓶颈二（并发维度）：挂载点写锁导致负扩展

KExt4 的 fsync / 回写路径持有**整个挂载点的写锁（独占）**，而普通 `write()`
只需读锁 → A 作业的 `write()` 被 B 作业的 fsync 挡在锁上排队几百毫秒。

证据链：

1. 同一作业并发惩罚：KExt4 顺序写家族 **11~26x**，Linux 只有 **1.7~3.9x**（§2.7）。
2. `write max`：并发 621.63 ms vs 串行 0.51 ms（§2.9）——等锁，不是 IO 慢。
3. 并发→单作业提升：KExt4 **17.8x**（2.28 → 40.61），Linux **3.13x**（67.23 → 210.53）。
4. 聚合吞吐：KExt4 12.87（自己单流的 0.27x），Linux 325.83（自己单流的 2.85x）（§2.8）。
5. Linux 并发时 5 个作业收敛到 64~67（带宽平分）；KExt4 并发聚合远低于自身单流，
   说明卡的不是带宽（§2.7）。

无 fsync 家族也证实了这点：KExt4 并发时 `W max` 仍有 14.5~20.6 ms
（宿主并发只有 0.15 ms），说明 **writepages 的挂载写锁同样挡住别人的
`write()`，不只是 fsync**。

### 3.5 瓶颈三：随机写的块分配 / 空闲空间搜索路径退化

`randwrite-4k` 是**串行 A/B 才暴露出来**的独立缺陷：

- 并发口径下它和其他写作业一样烂（1.22），看不出特殊性；串行化之后顺序写
  全部恢复到 47~55，随机写却纹丝不动停在 **2.68**。
- 同为 `bs=4k fsync=256`，只把顺序改成随机就掉 **17.8x**。
- Linux 侧对应是 114.29 → 148.15，**随机反而更快**（页缓存里两者本来不该有区别），
  所以这不是介质或设备属性。
- 三次开机 2.89 / 2.68 / 2.69，稳定复现（§2.6）。
- 同 VM 对比 **55.3x**（2.68 vs 148.15）。

排除法：串行下已无锁竞争（**不是锁**），同设备顺序写能到 47.62（**不是块层带宽**）。
方向指向随机写的**块分配 / 空闲空间搜索路径**。

### 3.6 关于「IO 越小越慢」的形状论（需要限定）

§2.5 的 KExt4 反超（1 MiB 大块领先 1.77~2.70x）加上「小块差距大、大块差距小」
的规律，指向「KExt4 每个 IO 有很高的固定开销，大块摊薄后就不明显」——
**如果是算法复杂度或数据结构的问题，不会呈现这种形状**。

⚠️ **但这条只对顺序写家族成立，`randwrite-4k` 是明确例外**：同样 `bs=4k`，
只改访问模式就掉 17.8x，这个形状**恰恰就是**算法/数据结构问题的特征。

准确表述：KExt4 同时存在「每 IO 固定开销过高」（影响顺序写全家）和
「随机写分配路径退化」（只影响随机写）两个独立缺陷，**前者掩盖了后者**。

### 3.7 综合

KExt4 的问题**不是 ext4 语义实现慢**，而是四条互相独立的开销：

1. fsync / 回写路径本身慢（零竞争下 p50 5.07x）；在顺序写家族上表现为
   「每 IO 固定开销过高、大块可摊薄」的形状 → §3.3（形状论证见 §3.6）
2. fsync / writepages 持挂载点写锁 → 并发负扩展 → §3.4
3. 随机写的块分配 / 空闲空间搜索路径退化 → §3.5
4. bdev 读路径无页缓存、无预读、4 KiB 串行切分 → 裸设备读比文件读还慢；
   只影响 `/dev/vda` 直读，**不影响**普通文件读 → §3.2

**修好其中任何一个都不会自动修好其它三个。** 1 是单流 5.18x 的来源，
2 是并发 29.5x 的额外放大器，3 只在随机写上出现，4 只在裸设备读上出现。

§2.11 的 daily-v2 暖缓存口径为 1 和 2 提供了第三组独立证据：去掉磁盘等待后
基础差距仍在 2~7x（纯软件路径），`fsync=64` 场景 28.0x，4 线程并发把差距
从 2.31x 放大到 5.23x。§2.12 的 harness 四路交叉验证在**另一个执行框架**上
复现了同一组结论，并把 1 精确到「回写的每页成本 60x、且不随批量摊薄」、
把优先级重排 → **见 §3.9**。

### 3.8 结论的演变记录（避免重复踩坑）

| 早期表述 | 现状 | 原因 |
|---|---|---|
| 单流差距 7.3x（40.61 vs 296.30） | **修正为 5.18x**（vs 210.53） | 296.30 是宿主直测，环境不可比 |
| 差距 90x / 146x / 58x | **废弃** | 同上，宿主口径 |
| 「Linux 并发只提升 1.4x」 | 补为「宿主口径 1.4x，**同 VM 实测 3.13x**」 | 之前只有宿主数据 |
| 「瓶颈不在 ext4 元数据逻辑」 | **限定为「不在顺序写的元数据逻辑」** | randwrite 是 ext4 层缺陷 |
| 「IO 越小越慢」形状论 | **限定为顺序写家族** | randwrite 是例外 |
| 聚合 0.27x vs 2.85x 当主证据 | **降级为示意，主证据改用 §2.7** | 聚合口径有瑕疵（§1.4） |
| 「第一瓶颈：块设备层（46.3x 实锤）」 | **证伪，改写为 bdev 读路径缺陷（§2.4 / §3.2）** | Linux 列 615.38 是页缓存命中 + 计时量化下限（p50 1 µs）；同一设备上 kext4 文件读 128k 达 61.07 MiB/s，反证块层不止 14 MiB/s |
| 「IO 越小越慢、大块摊薄固定开销」（§3.6 形状论） | **限定为原口径**：daily-v2 暖缓存下形状相反，块越大差距越大 | §2.11 + §2.12 双框架一致：读 3.98x→7.40x、写 2.34x→6.28x（自有）；读 3.87x→6.54x、写 3.14x→6.47x（harness）→ §3.9(2) |
| 「差距集中在读侧」（易被误读的表述） | **限定：daily-v2 文件 IO 路径上读写差距对称** | §2.12 ③/④：4k 读 3.87x vs 写 3.14x，128k 读 6.54x vs 写 6.47x，j4 读 5.17x vs 写 5.16x，mixed-rw-70 读写同为 2.75x → §3.9(3)。⚠️ §3.2 讲的是 `/dev/vda` 裸设备直读，与此无关，仍然成立 |
| 「`fsync=64` 的 28.0x 是孤证」（原 §4.8） | **已被 harness 独立复现（28.77x），并拆解出每页成本 60x** | §2.12 / §3.9(1)，不同框架、不同 fio 版本、不同轮次 |

### 3.9 双框架交叉验证（§2.12）带来的三条新结论

**(1) `fsync=64` 的 28x 可拆成「固定开销 + 每页开销」，病灶在每页开销。**

两侧都是 fsync-bound，所以比值干净（30 s 运行时间里花在 fsync 上的总时长
= 次数 × 平均延迟）：

| | fsync 次数 | 平均延迟 | fsync 总耗时 | 占运行时间 |
|---|---:|---:|---:|---:|
| X-Kernel `fsync=1` | 7,707 | 3.874 ms | 29.86 s | **99.5%** |
| Linux `fsync=1` | 21,242 | 1.400 ms | 29.74 s | 99.1% |
| X-Kernel `fsync=64` | 405 | 73.765 ms | 29.87 s | **99.6%** |
| Linux `fsync=64` | 10,933 | 2.564 ms | 28.03 s | 93.4% |

用 `fsync=1`（1 页脏页）与 `fsync=64`（64 页脏页）两点做线性拟合：

| | 固定开销 | 每 4 KiB 页 |
|---|---:|---:|
| X-Kernel | ~2.8 ms | **~1.11 ms** |
| Linux | ~1.38 ms | **~0.018 ms** |
| 比值 | 2.0x | **60x** |

- **固定开销只差 2.0x**，与 §3.3「零竞争下 fsync p50 5.07x」同量级；
- **每页开销差 60x**，这才是 `fsync=64` 崩到 28x 的真正来源——脏页攒够 64 个
  也完全没有摊薄，说明回写是「逐页、串行、无批量」的；
- 反推带宽 `64 × 4 KiB ÷ 73.76 ms = 3.39 MiB/s`，与实测 3.37 MiB/s 吻合，
  自洽。

**意义**：瓶颈一（§3.3）从「fsync 慢」被精确到「**回写的每页成本过高、且不随
批量摊薄**」。优化方向明确指向 writepages 的批量提交 / 请求合并，
**不是** fsync 系统调用入口。这也是当前性价比最高的单点：27x 差距 +
已证明占 100% 运行时间。

**(2) daily-v2 暖缓存口径下，差距随块大小放大——§3.6 的形状论在此不成立。**

| bs=4k → bs=128k | 读 | 写 |
|---|---:|---:|
| 自有框架（①/②） | 3.98x → 7.40x | 2.34x → 6.28x |
| harness（③/④） | 3.87x → 6.54x | 3.14x → 6.47x |

两个框架、两个 fio 版本给出同一形状。若差距只来自「每 IO 固定开销高」，
大块应当被摊薄、差距收窄；实际反而扩大约 2 倍
→ **除每 IO 固定开销外，还存在一层与数据量成正比、且效率更低的开销**
（用户/内核缓冲拷贝、页映射、分段提交是主要嫌疑；对照 §3.2 已定位到的
bdev 侧 4 KiB 切分 + 额外拷贝，文件路径可能有同类问题）。

⚠️ 这**不推翻** §3.6：那里的形状论基于 `kext4-write.fio` 家族
（`size=8m`、冷缓存、`fsync=256`、bs 4k~128k），口径不同。
准确表述是：**「大块摊薄」只在原口径成立，暖缓存 daily-v2 口径下形状相反。**

**(3) 文件 IO 路径上的差距是读写对称的，不要归因到「读侧」。**

③/④ 同口径逐对比较：4k 读 3.87x / 写 3.14x，128k 读 6.54x / 写 6.47x，
j4 读 5.17x / 写 5.16x，mixed-rw-70 读写同为 2.75x。
读写几乎同倍 → 开销落在**读写共用的 IO 提交 / 完成路径**上，不是某一侧专属。

⚠️ 与 §3.2 **无关**：§3.2 讲的是 `/dev/vda` **裸设备**直读（无页缓存、无预读、
4 KiB 串行切分、设备锁），那条结论仍然成立；daily-v2 全程走普通文件、
`direct=0`，一次都不碰裸设备。

**(4) 综合优先级（在 §3.7 四条之上重排）：**

1. **fsync / 回写的每页成本 + 无批量**（§3.9(1)）：27x，已证明占满运行时间 → 收益最大
2. **每 IO 固定开销**（§3.3 / §3.6）：影响全部 12 个作业，3~6.5x
3. **大块数据搬运效率**（§3.9(2)）：把 128k 的差距从 ~3x 额外推到 ~6.5x
4. **挂载点写锁的并发放大**（§3.4）：单线程 2.75x → 4 线程 5.17x，约 1.9x 放大器
5. **随机写块分配路径**（§3.5）与 **bdev 读路径**（§3.2）：口径专属，不在 daily-v2 里暴露

---

## 4. 局限与披露

1. **样本规模小**：`size=8m`，单次运行 0.013~6.6 s。Linux 侧只跑了 1 轮，
   KExt4 串行 A/B 跑了 3 轮。量化精度问题见 §1.3。
2. **两边内核成熟度不同**：Linux 是 `-dirty` 的 7.3.0-rc3（`#1 SMP PREEMPT`，
   defconfig，无额外调优），KExt4 侧是 X-Kernel 当前工作树。两边都不是发行版
   调优配置，属于「同等未调优」，但严格说不是同一成熟度级别。
3. **`direct=0`（buffered IO）是刻意的**：X-Kernel 对 `O_DIRECT` 是静默假阳性
   （不报错但走的还是缓存路径），用 `direct=1` 会得到一个假的「KExt4 很快」。
   代价是两边都含页缓存，但这正是同口径对比的意义所在。同理放弃了
   libaio / io_uring。
4. **还缺 Linux 侧的 `nfserial`**（无 fsync 家族的串行版）。所以
   「writepages 的挂载写锁也挡人」这条目前只有 KExt4 侧与宿主并发侧证据，
   没有同 VM 的 Linux 对照。要补的话给 `drive-linux.sh` 的 `serial)` 分支加一个
   `run_job nfserial` 即可，当前结论不依赖它。
5. **`kext4-blkdev.fio` 没有宿主对应物**：它读的是 guest 的 `/dev/vda`，宿主盘
   挂着根文件系统，拿它做基线口径不成立。所以 §2.4 的 Linux 列来自同 VM 对照，
   不是宿主。**而且那一列量的是 Linux bdev 页缓存命中，不是设备带宽**
   （`offset=1024m` + `invalidate=0`，4 个作业读同一段），比值只能按 §3.2 解读。
6. **读侧数据只在「新一次开机」下有效**：X-Kernel 没有可用的丢缓存原语
   （`posix_fadvise` / `madvise` / `sync_file_range` 基本是 `Ok(0)` no-op），
   同一次开机里先写后读得到的是页缓存命中。
7. **原始 JSON 是证据，勿覆盖**：`guest-write.json` / `out-write.json` 是并发版
   原始产物，重跑同名作业会覆盖。串行版用 `ws*` / `nfs*` / `solo4k` 前缀的独立
   文件名就是为了让两版共存。
8. **daily-v2 侧（§2.11）两边都只跑了 1 轮**，且 KExt4 侧 `dailyprep` 与
   `dailyv2` 的开机关系未确认（同一开机连跑的话，读作业的暖缓存是 prepare 残留
   + `pre_read=1` 双重作用，与 harness 原口径略有出入，但两侧对称故不影响对比）。
   ~~`fsync=64` 的 28.0x 目前只有这一份孤证，建议重复一轮确认。~~
   **→ 已解决：§2.12 用 harness（不同框架 / fio-3.38 / 不同轮次）独立复现
   28.77x，并给出每页成本拆解（§3.9(1)）。**
9. **harness Linux 基线（④）的取得方式需要披露。** harness 的
   `tests/linux-baseline/common.py::qemu_command` 里 `-append` 是**硬编码**的
   `root=/dev/vda rw console=… panic=-1`，既没有 `init=` 也没有任何 env 覆盖入口
   （对比 machine / memory / smp / accel 都留了 `LINUX_QEMU_*` 口子）。它靠
   initramfs 里的 `exec switch_root /newroot /root/linux-baseline/init`
   把测试脚本变成 PID 1。而 `build_initramfs` 在找不到 `linux-virt-*.apk` 时
   直接返回 `None`（→ 不加 `-initrd` → PID 1 变成 rootfs 的 `/sbin/init` →
   测试脚本永不执行、runner 等到超时）。
   解决办法是**自造一个极简 initrd**：只做 mount + `switch_root`，不装任何模块
   （自有内核的 ext4 / jbd2 / virtio_blk / virtio_pci 全为内建），经
   `LINUX_INITRD` 喂进去即命中 `build_initramfs` 第一行 `if initrd: return initrd`。
   **未修改任何 harness 代码。**
   构建脚本 [`../../../linux/harness-initrd/build-initrd.py`](../../../linux/harness-initrd/build-initrd.py)，
   产物 `initrd.cpio.gz`（908 KB）。注意 cpio 内必须自带 `dev/console`（5,1）
   字符设备节点——内核 exec `/init` 前要打开它作 stdio，此时 devtmpfs 尚未挂载；
   非 root 无法在宿主 `mknod`，脚本里是手写 cpio newc 头直接填 `rdevmajor/rdevminor`。
10. **harness 跑 Linux 默认 `accel=tcg`**，见 §1.5 的警告。④ 是显式
    `LINUX_QEMU_ACCEL=kvm` 跑的，已核对 `baseline_source.profile` 为
    `accel=kvm, cpu=host`，与 ③ 一致。tcg 那轮冒烟数据（score 11,350）
    **只用于验证链路通不通，不进任何对比表**。
11. **③④ 仍是单样本**（`samples=1`），无重复取中位数。X-Kernel 侧跨框架一致性
    很好（0.99~1.22x），**Linux 侧写作业抖动明显**（`rand-write-4k` 1.93x、
    `seq-write-4k` 1.63x）——buffered write 全落页缓存，成绩取决于回写时机。
    → 涉及 Linux 写侧的比值只能取同一对（③/④ 或 ①/②），**不能跨框架混用**。
12. **daily-v2 全程 `direct=0` + `size=32m`，工作集完全落在 1 GiB 内存的页缓存里，
    没有一次真正触达块设备。** 这套口径量的是「文件系统 + 页缓存 + 回写」，
    **不能用来评价 bdev / virtio-blk 驱动本身**（那是 §2.4 / §3.2 的口径）。
    反过来，§2.4 / §3.2 的裸设备结论也不能用来解释 §2.12 的读写对称性。
13. **④ 的 Linux 是 `-dirty` 的自编 7.3.0-rc3**（与 ② 同一个内核树），
    ③ 的 X-Kernel 是 10.0.0 工作树；两者与 ①② 不是同一轮次编译产物。

---

## 5. 产物索引

### 5.1 KExt4 fio 端到端测试（方法见 [`../fio/README.md`](../fio/README.md)）

| 文件 | 内容 |
|---|---|
| `guest-fio.csv` | KExt4 **并发**口径，23 行（blkdev 4 + nofsync 5 + prepare 4 + read 5 + write 5） |
| `guest-{write,read,nofsync,prepare,blkdev}.json` | 上述的 fio 原始 JSON |
| `guest-fio-serial.csv` | 串行 A/B，11 行 ⚠️ **有重名行**，见 [`../fio/README.md`](../fio/README.md) 陷阱 1 |
| `guest-wserial.json` / `guest-wserial-run1.json` | 串行 5 作业（两次采集，内容相同） |
| `guest-wserial2.json` / `guest-wserial3.json` | 串行 Run A / Run B（另两次开机） |
| `guest-wsolo.json` / `guest-wsolo-run1.json` | 单作业零竞争基线 |
| `host-fio.csv` | Linux 宿主**并发**口径，19 行（无 blkdev） |
| `host-fio-serial.csv` | Linux 宿主串行 A/B，11 行（wserial 5 + wsolo 1 + nfserial 5） |
| `host-{write,read,nofsync,prepare,wserial,wsolo,nfserial}.json` / `.log` | 宿主原始 JSON 与 fio 输出 |
| `guest-fio-daily.csv` | daily-v2 **暖缓存**口径（§2.11），12 行，`implementation=xkernel-kext4-daily` |
| `guest-dailyv2.json` / `guest-dailyprep.json` | daily-v2 主测 / 造文件的原始 JSON |

### 5.2 Linux 同 VM 对照测试（方法见 [`../../../linux/README.md`](../../../linux/README.md)）

| 文件 | 内容 |
|---|---|
| `linux-fio.csv` | Linux **并发**口径（§2.1~§2.5 的 Linux 列） |
| `linux-fio-serial.csv` | Linux **串行 / 单作业**口径，6 行，`implementation=linux-ext4-guest-serial` |
| `linux-guest-{write,nofsync,read,prepare,blkdev}.json` | 并发口径原始 JSON |
| `linux-guest-{wserial,wsolo}.json` | 串行 / 单作业原始 JSON |
| `linux-guest-selftest.json` | 注入与自动化链路的自检产物 |
| `linux-{boot1,boot2,read,selftest,serial}.console.log` | 各次开机的串口日志（含环境块与完成标记） |
| `linux-img-before.txt` | 注入前的 ext4 元数据基线 |
| `linux-fio-daily.csv` | daily-v2 **暖缓存**口径（§2.11），14 行（前 2 行是 prepare 造文件，非测试数据），`implementation=linux-ext4-guest-daily` |
| `linux-guest-dailyv2.json` / `linux-guest-dailyprep.json` | daily-v2 主测 / 造文件的原始 JSON |
| `linux-dailyv2.console.log` / `linux-dailyprep.console.log` | daily-v2 两次开机的串口日志 |

CSV 隔离原因：串行版单独写 `linux-fio-serial.csv`、daily-v2 单独写
`linux-fio-daily.csv` / `guest-fio-daily.csv`，避免与并发版的同名作业行
（都叫 `seqwrite-4k`）混在一张表里无法区分。

### 5.3 harness 框架侧数据（③④，不在本目录，见 §2.12）

相对本目录的路径前缀为 `../../starry-test-harness/`。

| 文件 | 内容 |
|---|---|
| `logs/daily/20261009-160143/artifacts/fio-ext4-baseline/results.json` | ③ harness + X-Kernel：14 条 metric（`index`=IOPS、`bw_bytes`、`lat_avg_us`、`lat_p99_us`、`io_count`），`score=280953.1`（rand-read-4k IOPS），`job_config` / `prepare_config` 内嵌完整作业文件 |
| `logs/daily/20261009-160143/cases/fio-ext4-baseline.log` | ③ 的串口日志，含 qemu 命令行（`-machine virt,gic-version=3 -cpu host -m 1g -smp 4 -device virtio-blk-pci`）与 `QEMU acceleration: kvm` |
| `logs/daily/20261009-160143/artifacts/fio-ext4-baseline/fio-raw.json` | ③ 的 fio 原始 JSON（需要 p50/max 分布时从这里取） |
| `daily-linux-baselines/linux/fio-ext4-baseline/aarch64/results.json` | ④ harness + Linux：同结构，`score=802457.3`；`baseline_source` 记录 QEMU profile 与 rootfs / kernel / workload / command 的 sha256、qemu 版本 |
| `tests/linux-baseline/{run.py,common.py,suite.toml,platforms.toml}` | ④ 的执行框架；`suite.toml` 只选 case，命令与资产复用 `tests/daily/` |
| `tests/daily/suite.toml` / `tests/fio/parse_daily.py` | ③④ 共用的命令码与解析器 |
| [`../../../linux/harness-initrd/build-initrd.py`](../../../linux/harness-initrd/build-initrd.py) + `initrd.cpio.gz` | 为 ④ 自造的极简 initrd（构建脚本与产物），背景见 §4.9 |

### 5.4 不属于这两项测试的文件

`all.csv` / `rsext4.csv` / `ext4_rs.csv` / `kext4.csv` / `kext4.log` 属于父目录
那套组件级 bench，见 [`../README.md`](../README.md)。
