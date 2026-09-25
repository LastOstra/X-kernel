# KExt4 组件级基准测试 —— kext4 / ext4_rs / rsext4 三方对比

## 1. 这个测试在测什么

回答一个问题：**同样一份「分块连续写 / 读 2 MiB 文件」的工作量，三个 Rust ext4
实现各自的开销是多少？**

三个被测对象：

| 实现 | 形态 | 代码位置 | 承载介质 |
|---|---|---|---|
| `rsext4` | 宿主用户态库 | `../../linux/rsext4/src/bin/bench.rs` | `RamBlockDev`（纯内存） |
| `ext4_rs` | 宿主用户态库（第三方 vendored） | `../../linux/ext4_rs/src/bench_main.rs` | `RamDisk`（镜像文件读进内存） |
| `kext4` | X-Kernel 内核态文件系统 | `../src/bench.rs`（`#[cfg(unittest)]` 门控） | 内核手工合成的块设备（约 8 MiB，含 1024 块日志） |

三方都**直接操作块设备抽象，不经系统调用、不经 VFS、不经页缓存**。所以本测试测的是
「文件系统实现本身的 CPU 与元数据开销」，**不是端到端 IO 性能**。这一点决定了结果的
适用范围，见第 7 节。

## 2. 文件清单

```
bench.conf          共享参数（被所有 run-*.sh source）
run-all.sh          一键跑三方 + 合并 all.csv
run-rsext4.sh       只跑 rsext4
run-ext4-rs.sh      只跑 ext4_rs
run-kext4.sh        只跑 kext4（走 make UNITTEST=y ... run，在 QEMU 里）
prepare-image.sh    为 ext4_rs 用 mkfs.ext4 造一个空白镜像
results/            产物目录（⚠️ 与其它测试共用，见第 8 节）
fio/                另一套独立的 fio 端到端测试，与本测试无关，见 fio/README.md
```

## 3. 复现

```bash
cd fs/filesystems/kext4/test

# 一键全跑
bash run-all.sh

# 或分别跑
bash prepare-image.sh   # 只有 ext4_rs 需要
bash run-rsext4.sh
bash run-ext4-rs.sh
bash run-kext4.sh       # 需要仓库根先 cp platforms/kplat-aarch64/qemu_defconfig .config && make defconfig
```

前置依赖：

- 宿主 nightly Rust 工具链 `+nightly-2025-05-20`（`bench.conf` 里的
  `HOST_TOOLCHAIN`；rsext4 用 edition 2024、ext4_rs 用 `error_in_core`，都需要它）。
- `mkfs.ext4` / `tune2fs` / `dumpe2fs`（e2fsprogs，仅 ext4_rs 需要）。
- `run-kext4.sh` 依赖完整的 Makefile/Kconfig 构建流程，且请求 `ACCEL=y`（KVM）。
  **注意**：xkmake 探测不到 `/dev/kvm` 时会**静默退回 TCG**，时间被成倍放大。
  脚本会打印一行「加速器：KVM/TCG」，看结果前先确认它。

## 4. 参数（`bench.conf`）

| 变量 | 值 | 含义 |
|---|---|---|
| `PAYLOAD_MIB` | 2 | 被测文件大小。**三方一致，这才是真正被计时的工作量** |
| `ROUNDS` | 3 | 每个（负载, 块大小）组合重复次数 |
| `BLOCK_SIZES` | 4096 16384 65536 131072 | 每次 IO 的块大小档位 |
| `RSEXT4_IMAGE_MIB` | 32 | rsext4 容器大小（见下方「容器为何不统一」） |
| `EXT4_RS_IMAGE_MIB` | 8 | ext4_rs 容器大小 |
| `RUN_DIR` | `/var/tmp/kext4_bench` | 中间产物目录 |

**容器为何不统一**：rsext4 的 mkfs 元数据开销大（inode 表固定占 512 块，
`inodes_per_group=8192`，再加日志预留），实测 8/16 MiB 镜像 mkfs 直接失败
（Corrupted），最小可用容器是 32 MiB。但 rsext4 实测吞吐与容器大小无关
（32/64/128 MiB 都约 107 MiB/s 写），所以容器不同不影响公平——被计时的
2 MiB 工作量相同。

**cargo 为何要离开目录树**：cargo 会从当前工作目录向上搜索所有
`.cargo/config.toml`，仓库根那份用了新版 include 语法，`+nightly-2025-05-20`
解析不了会报错。所以宿主侧一律 `cd /var/tmp` 再用 `--manifest-path` 指回项目，
两个项目也都声明了独立 `[workspace]`。

## 5. 输出格式

三方统一输出 7 字段 CSV（无表头，`all.csv` 有表头）：

```
implementation,workload,block_size_bytes,size_bytes,round,elapsed_s,throughput_mib_s
```

`workload` 取值：`write`（创建并扩展文件）/ `overwrite`（预分配后 DataOnly
覆盖）/ `read`。

## 6. 结果

`results/kext4.csv` 的 3 轮均值（MiB/s）：

| 块大小 | kext4 write | kext4 overwrite | kext4 read |
|---|---|---|---|
| 4 KiB | 0.435 | 30.91 | 18.64 |
| 16 KiB | 1.680 | 36.70 | 16.12 |
| 64 KiB | 5.963 | 38.55 | 16.19 |
| 128 KiB | 10.380 | 38.91 | 15.78 |

`results/rsext4.csv` / `results/ext4_rs.csv` 的 3 轮均值（MiB/s）：

| 块大小 | rsext4 write | rsext4 read | ext4_rs write | ext4_rs read |
|---|---|---|---|---|
| 4 KiB | 169.07 | 2629.06 | 176.97 | 3323.71 |
| 16 KiB | 287.43 | 2405.52 | 664.75 | 3948.64 |
| 64 KiB | 351.96 | 2563.85 | 1765.18 | 4139.20 |
| 128 KiB | 365.42 | 2540.32 | 2387.20 | 4386.58 |

`kext4 write - kext4 overwrite` 就是**日志 + 同步 checkpoint 的开销**：
4 KiB 档 0.435 vs 30.91，差 71 倍。

## 7. 比较口径（看数字前必读）

三方的绝对数值**不能画等号**，有 4 处系统性不对称：

1. **运行环境**：rsext4 / ext4_rs 跑在宿主真实 CPU 上（用户态进程）；
   kext4 跑在 QEMU 虚拟机里。即使 KVM 生效，也仍隔着 VM exit、
   guest 内核调度等一层。
2. **代码路径**：kext4 走**组件级**路径（手工合成超级块/位图，直接对 inode
   读写），跳过 mount / 根 inode / namei；宿主两方走 mkfs + mount + open 的
   完整路径。
3. **冷缓存**：kext4 读测试无法重新挂载，改用「清空元数据块缓存 + 重载 inode」
   模拟冷缓存；宿主两方用 remount / reopen。
4. **日志轴**：宿主两方都**无日志**（rsext4 显式关、ext4_rs 根本没实现）；
   kext4 的「创建+扩展」写路径**强制要日志，关不掉**。所以 kext4 报两组写，
   与宿主写负载可比的是 `overwrite`，不是 `write`。
   另外 kext4 装的测试日志**没有 revoke 特性，每次提交都同步 checkpoint**，
   这是偏保守（对 kext4 不利）的方向。

**正确用法**：kext4 的数字单独看趋势（块大小变大时吞吐怎么变），与宿主两方
比的是「形状 / 相对关系」，不是「谁快多少倍」。这些差异在 `../src/bench.rs`
的模块文档里也有记录。

### ext4_rs 数据口径披露

ext4_rs 原版有 bug：`get_last_extent()` 在 extent 树 `depth=0`（根内联在 inode
里）时，错误地把内联根当磁盘块去 load，导致对同一文件**第二次** `write_at`
就崩溃（它自带的 `main.rs` 只做一次超大 `write_at`，从未触发此路径）。

为拿到与另两方同口径的「分块连续写」数据，对该函数打了一处最小修复
（`depth=0` 时直接读内联根，照搬同项目已正确的 `find_extent` 写法）。
**所以上表 ext4_rs 数字是「修复后」的结果，非原始 vendored 代码。**
修改位置：`../../linux/ext4_rs/src/ext4_impls/inode.rs`。

## 8. 已知数据不一致（复现时注意）

1. **`results/all.csv` 是陈旧的，不要用它看 kext4**。
   `all.csv` 里的 kext4 行来自「还没加 overwrite 组」的那次运行
   （write 4 KiB = 0.521，且无 overwrite 行）；`results/kext4.csv` 才是最新一次
   （write 4 KiB = 0.434，含 12 行 overwrite）。两者混着看会得到 n=6 的假重复。
   重跑 `run-all.sh` 会重新生成一致的 `all.csv`。
2. **`results/` 是本测试与其它测试共用的产物目录**。属于本测试的只有：
   `all.csv`、`rsext4.csv`、`ext4_rs.csv`、`kext4.csv`、`kext4.log`。
   其余文件（`guest-*.json`、`host-*.json`、`linux-*`、`*-fio*.csv`）由
   [`fio/`](fio/README.md) 和 [`../../linux/`](../../linux/README.md) 那两套测试产生，
   不要拿它们和本测试的 CSV 混算。
3. **`../../linux/` 整个目录被 `.gitignore` 忽略**（`.gitignore` 第 58 行
   `/fs/filesystems/linux/`）。所以 `rsext4` / `ext4_rs` 源码**没有进版本控制**，
   只有 kext4 侧（本目录）进了。换机器复现需要先自行取回这两份代码。

## 9. 结论与本测试的局限

组件级 bench 给出 kext4 `write` 4 KiB ≈ **0.435 MiB/s**，比宿主两方慢约 400 倍。
但这个数字叠加了四重不利口径（QEMU + 组件级路径 + 强制日志 + 无 revoke/同步
checkpoint），**无法判定是 bench 本身有问题，还是 KExt4 真的这么慢**。

这就是本测试的边界：它能把「日志 + 同步 checkpoint」这一项开销单独摘出来
（`write` vs `overwrite` 差 71 倍），这是三方 bench 独有的价值；但它给不出
任何可用于对外声称的端到端性能数字。

要端到端数据，需要走完整的 `syscall → VFS → 文件系统 → 页缓存 → 块层 → 设备`
链路。本仓库里另有一套独立的 fio 测试做这件事，与本测试不共享脚本、不共享口径：

- [`fio/README.md`](fio/README.md)：X-Kernel + KExt4（QEMU guest）端到端 fio 测试，
  基线是**宿主直测**的真 Linux ext4。
- [`../../linux/README.md`](../../linux/README.md)：真 Linux 内核在**同一台 QEMU/KVM
  虚拟机、同一份 `disk.img`** 上跑同一批 fio 作业，作为 KExt4 的同环境对照。

那两套测试复用了本目录的 `results/` 作为产物落点，仅此而已。
