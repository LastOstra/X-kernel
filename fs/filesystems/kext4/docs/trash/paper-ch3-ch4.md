# 第 3 章 总体设计

## 3.1 设计目标与总体原则

### 3.1.1 设计目标

kext4 的目标是：在 X-Kernel 中实现一个**零 `unsafe` 代码的、可写的 ext4 文件系统核心**，
以 Rust 的可执行语义取代传统 C 实现中依赖编程纪律保证的一致性不变量，同时在磁盘格式、
崩溃恢复语义上与 Linux ext4 保持互操作（可通过 e2fsprogs/e2fsck 校验）。以此为总目标，本章给出总体设计；第 4 章逐机制展开实现。

传统 Linux ext4 中，"磁盘格式合法、元数据块不悬空、日志提交与空间释放有序、分配账目不分离"
这类不变量主要由三类手段保证：JBD2 日志协议（崩溃一致性）、C 语言的结构体访问纪律（内存安全）、
以及长期积累的精确定序（正确性）。这些手段都依赖**人的执行**，一旦出现未覆盖路径即退化为
未定义行为或静默数据损坏。kext4 的设计方针是：凡能用类型系统、所有权模型与显式错误面表达的不变量，
一律在"写代码时"由编译器强制；必须留在运行期的协议性不变量（如日志提交顺序、恢复点），
则收敛到单一对象与单一状态机中，杜绝"多个入口各自凭纪律保持一致"。

### 3.1.2 总体设计原则

本文称以下五条为总体设计原则，记为 P1~P5，第 4 章每个机制以 P 索引回指这些原则。

- **P1 先校验后发布（validate-before-publish）**：任何元数据修改事务在**首次元数据访问之前**，
  完成格式、目标状态、可用空间、日志 credits 与 extent 可表达性的全部校验；分配器在私有副本上
  完成计算后再发布。校验通过后发生的错误视为不变量违例，以日志中止（journal abort）处理，
  不跨系统调用回滚已发布的字节——这与 Linux JBD2 的失败语义一致，避免在
  "日志事务系统"之外再建立一套系统调用级回滚机制。
- **P2 生命周期与所有权显式化**：资源（元数据缓冲区写访问权、日志 credits、事务成员资格、
  extent 路径所有权）以 RAII 句柄或单所有权对象表达，不依赖隐式引用计数与运行期抽查。
- **P3 一致性边界收敛为单一对象**：生产路径只存在唯一的日志身份 `MountedJournal`；
  事务相位状态机（Running → Committing → Checkpoint → Finished）与该日志身份内聚
  （见 3.3.2），不复制提交载荷，不保存指向其他协调者的引用。
- **P4 显式 unsupported 错误面**：未实现的磁盘能力通过显式 `UnsupportedKind` 错误暴露
  （见 4.3），绝不把不完整格式静默挂载为可写。
- **P5 核心 forbid unsafe**：核心 crate 以 `#![forbid(unsafe_code)]` 编译；
  unsafe 与设备相关细节全部留在核心边界之外。

## 3.2 系统架构

### 3.2.1 总体层次

kext4 分为三个层次（图 3-1）：运行态适配层、受检存储核心、块设备层。

```
KVFS 系统调用 / PageCache
        │
        ▼
┌───────────────────────────────────────────────┐
│  fs/bridges/kext4_vfs  （运行态适配层）         │
│  VFS 对象生命周期、AddressSpace、file ops      │
└───────────────────────────────────────────────┘
        │
        ▼
┌───────────────────────────────────────────────┐
│  kext4 受检存储核心（本文对象，#![forbid(unsafe_code)]）│
│  Ext4Filesystem（挂载总状态）                   │
│    └── MountedJournal（唯一日志身份）            │
│  disk / buffer / jbd2 / extent / allocators / │
│  namei / truncate / xattr / orphan            │
└───────────────────────────────────────────────┘
        │
        ▼
        block::BlockDevice（VirtIO 等真实驱动）
```

*图 3-1 kext4 总体分层架构*

### 3.2.2 核心与适配层划分

划分依据是**一致性不变量归属**而非模块大小：ext4 磁盘格式、元数据缓冲所有权、日志事务、
extent 与分配账目等不变量全部归核心持有；KVFS 的 `VfsInode` 身份、PageCache、
打开引用计数等对象生命周期归适配层持有。核心通过 `SuperBlockOperations`、
`AddressSpaceOperations` 与 VFS inode 操作接口暴露能力，不做任何 VFS 相关的状态管理；
适配层不拥有任何 ext4 磁盘状态。这一划分保证"改适配层不影响磁盘一致性，改核心不影响
VFS 生命周期"，也保证所有权边界（P2）不被跨层引用破坏。

### 3.2.3 与块层的关系

核心不直接触碰设备驱动，统一经 `block::BlockDevice` 表达块读写与刷新。核心内部的
`FilesystemDevice`（[io.rs](src/io.rs)）只承担"设备块 ↔ 文件系统块"的地址空间换算，
并校验设备块大小与文件系统块大小的整除关系及设备容量边界。异步请求完成通知与中断属于
块/驱动层的职责，核心按同步读写组织事务与检查点，待通用异步接口可用后再接入
（见第 6 章展望）。

## 3.3 核心数据结构与生命周期

### 3.3.1 Ext4Filesystem：挂载总状态

`Ext4Filesystem`（[superblock.rs](src/superblock.rs)）充当类似 Linux `ext4_sb_info` 的
挂载级聚合状态，持有：immutable 几何参数（`FilesystemLayout`：块大小、块总数、组数、
描述符表位置与尺寸、每组 inode 表块数）、feature 协商结果、group descriptor 状态、
分配器状态（含 per-group 的 free-extent 缓存 `BlockGroupFreeExtentCache`）、
以及唯一的日志身份 `MountedJournal`。几何参数在挂载生命周期内不可变，因此普通
inode 读写与回写路径无需反复取得挂载级锁即可读取块大小。

### 3.3.2 MountedJournal：唯一的日志身份

`MountedJournal`（[journal.rs](src/journal.rs)）是生产路径唯一的期刊身份（P3）。它聚合：
磁盘 journal superblock（含序列号、`s_start`、`s_head`）、事务引擎
（`JournalTransactions`，唯一运行中事务对象）、以及以 FIFO 组织的检查点队列。事务相位
状态机（Running → Committing → Checkpoint → Finished）只在 `RuntimeTransaction`
上推进，且该对象由挂载期创建的 `MountedJournal` 持有，**checkpoint 只保存该对象本身**，
持久化证据属于其 Checkpoint 相位；既不复制提交载荷，也不保存指回其他协调者的引用。
因此"挂载期内有多少个消费者"不影响日志状态的一致性——这是 P3 的直接收益：
**并发边界收敛为一个对象，而非一组需要彼此对齐的对象**。

### 3.3.3 类型系统基础

为落实"类型承载不变量"，核心定义了两组基础类型：

1. **语义新类型**：`FilesystemBlock`、`PhysicalBlock`、`LogicalBlock`、`InodeNumber`、
   `BlockGroupNumber`、`BlockCount`（[types.rs](src/types.rs)）。不同语义的整数互不赋值，
   编译期杜绝"文件块号当设备块号、块号当 inode 号"这类传统 C 代码中常见的混淆。
2. **受检结果类型**：所有核心对外操作返回 `Ext4Result<T>`，错误分为四类语义：
   `CorruptKind`（磁盘校验失败）、`ChecksumTarget`（指明校验来源）、`UnsupportedKind`
   （能力未实现，P4）、驱动/设备错误。错误分类是第 5 章验证矩阵的制表依据，
   也是适配层判断"能否继续挂载/写"的输入。

## 3.4 与 Linux ext4 的语义对齐与范围界定

### 3.4.1 对齐语义

为保证互操作（e2fsck 通过）与可移植认知，核心对以下 Linux ext4 语义做了忠实对齐：

| Linux ext4 语义 | kext4 对应实现 | 意义 |
|---|---|---|
| `i_disksize` 与 VFS `i_size` 分离 | `Ext4Inode::disk_size()` 与 KVFS 侧 VFS 可见大小分离 | 回写/truncate 未完成时两者可暂时不同 |
| 两阶段 truncate | `Ext4PreparedTruncate` 的 prepare/finish 令牌（见 4.8） | 与 VFS PageCache 调整顺序一致 |
| legacy orphan list | 核心独有 orphan 链路管理与恢复遍历 | 崩溃后完成被中断的 truncate/驱逐 |
| Orlov 组选择 + flex group | mballoc 层的组选择与阈值探测（见 4.7） | 目录与数据局部性 |
| delayed allocation 记账 | inode 侧 logical-block 集合 + 挂载级 reservation 聚合 | 对应 `i_es_tree` 与 `s_dirtyclusters_counter` |
| JBD2 revoke | v2 期刊的 revoke feature 升级与 revoke 记录写入（见 4.5） | 保证已释放元数据块不被旧事务 metadata image 复用 |

### 3.4.2 显式排除与范围界定

以下能力**明确排除**在当前范围，并统一以 `UnsupportedKind` 显式拒绝（P4）：
mmap/direct I/O 与缓冲写的一致性、freeze/unmount 生命周期钩子、后台 checkpoint worker；
`EXT4_HUGE_FILE_FL` 的块单位记账、external journal、ext4 orphan-file 格式、
EA-inode 与 inline-data 写契约、加密/大小写折叠目录名语义。范围表既定义了本文验证的边界，
也是"未实现即显式失败"方针（P4）的落点：任何被排除的能力都不会被误挂载为可写。

## 3.5 本章小结

本章确立了五条总体设计原则（P1~P5）、三层次架构、`Ext4Filesystem` 与 `MountedJournal`
两个核心对象，以及与 Linux ext4 的语义对齐与范围界定。第 4 章将按"关键机制"组织实现细节，
并通过启发式地证明"选取的机制覆盖主写路径的全部一致性边界"来保证设计的完备性。

---

# 第 4 章 关键机制实现

## 4.1 关键机制的选取准则

本节先说明第 4 章为什么按以下六个机制组织，而不是按模块清单罗列。

**选取准则**：将一次文件写操作的数据路径剖开，它必须依次穿过六道关卡，每一道关卡守住一种
**独立的一致性命边界与生命周期边界**。这六个关卡就是"关键机制"——它们是主写路径上
不可省略的完备集合（表 4-1），缺少任何一个，写操作要么产生未受检的磁盘字节，要么产生
悬空的元数据引用，要么在崩溃后丢失一致性。

| # | 机制 | 守住的一致性边界 | 对应代码 |
|---|---|---|---|
| 1 | 磁盘格式的受检解码与校验 | 外部磁盘数据信任边界 | `disk/`、`error.rs`、`types.rs` |
| 2 | 元数据缓冲区与访问权管理 | 缓冲区内存安全边界 | `buffer/` |
| 3 | JBD2 日志与事务 | 崩溃一致性边界 | `jbd2/`、`journal.rs` |
| 4 | 基于 ExtentPath 的 extent 树更新 | 逻辑—物理映射一致性边界 | `extent/` |
| 5 | 块与 inode 分配器 | 空间账目一致性边界 | `mballoc.rs`、`balloc.rs`、`ialloc.rs`、`bitmap_allocator/` |
| 6 | 名称空间修改与 truncate/orphan 恢复 | VFS 语义—持久化语义边界 | `namei.rs`、`truncate.rs`、`orphan.rs`、`xattr.rs` |

*表 4-1 关键机制与一致性边界的对应*

**剔除与归并说明**：`dir`/`dirhash` 是机制 6 的内部组成设施（HTree 属于名称空间修改），
不单列；`superblock.rs` 的挂载逻辑、`io.rs` 的块 I/O 换算、`types.rs` 的类型基础
已在第 3 章交代，不占机制名额；PageCache 属于适配层职责，核心只暴露地址空间接口。

## 4.2 机制间的协作关系

六机制中，机制 1 与机制 3 是两个**贯穿者**，机制 2、4、5 形成纵向**数据流水线**，
机制 6 是组合调度者（图 4-1）：

```text
                 ┌──────────────────────────────────────────────┐
                 │ 机制1 受检解码（所有读取的前提）                │
                 └──────────────────────────────────────────────┘
                                        ▼
  ┌──────────────┐   ┌──────────────┐   ┌──────────────┐   ┌──────────────┐
  │ 机制6 语义层 │ → │ 机制2 缓冲    │ → │ 机制4 extent │ → │ 机制5 分配器  │
  │ namei/       │   │ 访问权       │   │ ExtentPath   │   │ mballoc/     │
  │ truncate/    │   │              │   │              │   │ allocator    │
  │ orphan       │   │              │   │              │   │              │
  └──────────────┘   └──────────────┘   └──────────────┘   └──────────────┘
        ┃       ⇑          ⇑                 ⇑                   ⇑
        ┗━━━━━━━╋━━━╋━━━━━╋━━━━━━━━━━━━━━━━━╋━━━━━━━━━━━━━━━━━━━┛
               ┌──────────────────────────────────────────────┐
               │ 机制3 JBD2 日志与事务（所有写入的前提）         │
               └──────────────────────────────────────────────┘
```

*图 4-1 关键机制依赖关系*

关系要点：

1. **机制 1 是贯穿者 A**：任何 on-disk 字节进入内存之前必须经过受检解码（校验和、
   feature 协商、类型转换）。机制 2~6 全部依赖它，因此它是依赖图的最上游，而非
   "第一个并列机制"。
2. **机制 3 是贯穿者 B**：任何元数据修改必须持有 `JournalHandle` 才能取得缓冲区
   写访问权；检查点以 FIFO 自成队列。机制 4/5/6 的写入全部在机制 3 的包裹内完成，
   机制 3 是它们的**一致性框架**而非又一层数据加工。
3. **纵向流水线（2 → 4 → 5）**：插写一个数据块时，语义层经缓冲读回目录/inode 块，
   请求分配（机制 5 先拿到物理块），再以 `ExtentPath` 更新映射（机制 4）；truncate
   时顺序反向（先收缩 extent 再释放块）。论文统一在这两条路径上复用同一组机制。
4. **机制 6 是组合者**：它把 2~5 组装成对 VFS 可见的 create/unlink/rename/truncate/
   evict 操作，并承担"持久化恢复点"义务（truncate/orphan 的强制提交），是唯一同时
   触碰恢复期语义的机制。

## 4.3 机制 1：磁盘格式的受检解码与校验

### 4.3.1 机制设计

superblock 的 compat/incompat/ro-compat 三类 feature 位图分别用独立的
`bitflags` 类型表示（[features.rs](src/disk/features.rs)），解码使用
`from_bits_retain` 保留未知位，避免把不同类别中数值相同的位混为一类，从而保证
挂载协商能报告**原始**的 unsupported 位。磁盘结构采用分层 codec（[disk/codec.rs](src/disk/codec.rs)），
读写路径共享同一套编解码函数，避免"解析一处、序列化另一处"导致的两者不一致。
校验和（CRC32C）经 `ChecksumTarget` 枚举标注来源（superblock、group descriptor、
inode、extent 块、目录块、xattr 块、journal 块），可由验证层精确报告损坏位置。

### 4.3.2 内存安全落实（P1/P4/P5）

- 不可信磁盘字节到内部类型的转换全程无 `unsafe`，未通过域校验与校检和的结构直接返回
  `CorruptKind`，不进入后续路径；
- 新类型（`FilesystemBlock`/`InodeNumber` 等）从解码处建立，此后编译器强制语义隔离（P5）；
- 协商不通过的 feature 一律进入 `UnsupportedKind` 显式失败面（P4），配合 3.4.2 的范围表，
  保证"未实现即不静默放行"（P1 的挂载期体现）。

## 4.4 机制 2：元数据缓冲区与访问权管理

### 4.4.1 机制设计

核心的元数据缓冲层（[buffer/](src/buffer/mod.rs)）维护磁盘元数据块的内存缓存：
`MetadataBuffer` 是不可变快照（`Arc<[u8]>`）；唯一可写入口是
`MetadataWriteAccess`，它绑定（槽位 `MetadataBufferSlot`, 所属事务 `TransactionId`）
二元组，提供 `replace_bytes`/`update_bytes`/`mark_dirty`/`snapshot` 等操作；
`MetadataWriteback` 保存检查点写入的字节证据。层内维护槽位状态机，管理
"空闲 → 干净 → 脏 → 正在检查点"状态（[slot.rs](src/buffer/slot.rs)），
并通过 `Ext4MetadataIo` 统一落盘。

### 4.4.2 内存安全落实（P2）

- **写访问权以 RAII 句柄发放**：调用方只能通过 `MetadataWriteAccess` 修改元数据字节，
  而该句柄又只能从"持有事务句柄且已为槽位登记成员资格"的路径取得——**写权限与
  事务成员资格绑定**，杜绝"先改字节、后记账"的时序漏洞；
- 缓冲区写访问权携带所属事务 id，任何引用无法逃逸到其所属事务之外；
- 修改沿 `update_bytes` 的"快照-更新-置换"语义进行，避免就地改写与并发读者交错。

## 4.5 机制 3：JBD2 日志与事务

### 4.5.1 机制设计

`JournalHandle`（[transaction.rs](src/jbd2/transaction.rs)）只维护两类成员资格：
credits（事务预算）与 metadata/revoke 记录；`JournalCredits` 表达预算度量。事务相位
`RuntimeTransaction` 依次经历 Running、Committing、Checkpoint、Finished；
`persist_journal_commit` 负责提交持久化，`finish_journal_checkpoint` 独立推进
home-block 检查点；`scan_journal` 与 `replay_scanned_journal` 完成崩溃扫描回放。
磁盘侧：挂载期首个事务前完成 v1→v2 的 revoke feature 升级（`enable_superblock_revoke`），
clean journal 的首次提交先持久化非零 `s_start` 再写提交块，保证"激活与提交块之间掉电"
能被识别为 active 日志而非空日志；`s_head` 只作为 clean/unmount 信息，不被当作活跃期
运行态 head（[superblock.rs](src/jbd2/superblock.rs)）。

### 4.5.2 内存安全落实（P3，兼 P2）

- **相位状态机内聚于唯一 `MountedJournal`**（3.3.2）：不存在"第二个 journal 协调者"，
  checkpoint 队列只保存事务对象本身，从结构上排除跨对象状态不一致；
- **handle 显式 stop 归还 credits**，失败通过 journal abort 传播，不建立第二套回滚事务——
  与 Linux JBD2 语义一致，避免"日志一致性"与"系统调用回滚"两套机制相互污染；
- 释放路径的 revoke 记录与事务成员资格同源生成，保证已释放元数据块不可能被
  更老的未检查点事务的旧映像复用（checksum + revoke 双重拦截）。

## 4.6 机制 4：基于 ExtentPath 的 extent 树更新

### 4.6.1 机制设计

extent 树更新以 `ExtentPath`（[mutate.rs](src/extent/mutate.rs)）为核心：
路径保存从 inline root 到目标叶子的**每一层**缓冲槽、选中表项与逻辑上下界；
常规插入（`insert_extent_mapping`/`insert_inline_extent_mapping`）与 unwritten 转换
（`convert_unwritten_extent_range`）在同一路径内完成，**不进入全树重写**；
局部 split 均衡新旧节点，避免"满节点 + 单条节点"使后续插入反复分配元数据块；
空叶被 prune。范围删除仅在完整范围属于同一叶子时局部更新，跨叶删除在任何元数据写入前
回退全树重写（与 truncate planner 共享估算）。查询侧 `BlockMapping` 以三态
（Mapped/Hole/Unwritten）表达映射结果，与 Linux 语义一致。

### 4.6.2 内存安全落实（P2、P1）

- **路径所有权随路径传递**：每层字节直接移入路径，无 parent sidecar 再拷贝引用，杜绝
  "路径持有悬空缓冲引用"的借用问题（P2）；
- **可表达性先校验**：插入/转换前先验证目标树的深度、空间与（需要改写的）现有/新增
  元数据块数目，不满足即提前失败，避免在事务内构造出运行期才能发现的半成品树（P1）；
- 通过 `BlockMapping` 三态枚举，空洞、已分配未写与已初始化数据在类型层面可区分，
  "读 unwritten 区返回零"由类型语义保证而非运行期分支。

## 4.7 机制 5：块与 inode 分配器

### 4.7.1 机制设计

分配器分两层：策略层 `mballoc`（[mballoc.rs](src/mballoc.rs)）持有
Linux `ext4_allocation_request` 式输入（逻辑起始、物理 goal、期望长度、最小长度、
允许部分分配标志 `Ext4AllocationFlags`），维护 per-group 的 order-bucket 空闲 extent
缓存（`BlockGroupFreeExtentCache`），并实现 Linux 风格 Orlov inode 组选择
（flex group、阈值、二次探测、回退阶段）；记账层 `balloc`（[balloc.rs](src/balloc.rs)）
负责在 bitmap、group descriptor 与 superblock 上执行日志化的置位/清位与计数器更新。
`ialloc` 对称处理 inode 侧分配与释放；`bitmap_allocator/` 提供两套位图实现的共用抽像
（`BlockAllocation`/`BlockRunAllocation`、`BlockGroupRange`/`InodeGroupRange`）。

### 4.7.2 内存安全落实（P1、P3）

- **先计算后发布**：分配决策先在 bitmap 与 descriptor 的私有副本上完成，把物理块与
  记账同时确定后再统一发布（P1），杜绝"账目已改而 bitmap 未改"的半态；
- **账目原子性**：分配计数与 group descriptor 更新处于同一事务（P3），任何时刻
  free-block 计数器与位图的一致性由日志保证，statfs 与分配路径共享同一观察面；
- 记账常量（如 `BLOCK_ALLOCATOR_METADATA_CREDITS`）显式固定每次分配的元数据 credits，
  配合 4.5 的 credits 机制在事务打开前完成预算（P1）。

## 4.8 机制 6：名称空间修改与 truncate/orphan 恢复

### 4.8.1 机制设计

名称空间修改（[namei.rs](src/namei.rs)）覆盖 create/mkdir/unlink/rmdir/rename/
symlink/硬链接及 HTree 插入、叶子分裂、one-block 线性目录转索引目录
（`Ext4NamespaceCreate/Link/Remove/Rename`），全部在单一日志事务内完成
dirent 与 inode 更新，rename 按"准备→替换→删除→收尾"保证父链接计数与 `..` 一致。

truncate 以 `Ext4PreparedTruncate`（[truncate.rs](src/truncate.rs)）表达
prepare/finish 两阶段令牌，增长在提交更大的磁盘尺寸前把旧 EOF 尾部清零，收缩
置零部分 EOF 块、删除尾部 extent、释放块并更新 extent 记账，随后由显式恢复
（journal replay 或 orphan 遍历）完成 nlink>0 的中断截断与 nlink==0 的最终驱逐。
零链接驱逐采用三阶段 `EvictionHandle`：阶段 A 将 inode 加入 legacy orphan 列表并释放
external xattr 块（**暂不动 extent**，extent 树即待释放块的持久记录，防止阶段间崩溃泄漏
物理块）；阶段 B 分批、每批一个全新事务地原子截断 extent 并释放相应物理块；阶段 C
更新元数据、移出 orphan、释放 inode 槽位。

### 4.8.2 内存安全落实（P1、P3）

- **前置校验完备**：parent/name 验证、目标 dirent 查找、inode 类型与磁盘格式约束、
  credits 预算全部在事务内首次元数据访问前完成（P1）；
- **恢复点显式**：truncate 与 orphan 更新强制提交，先建立持久化恢复点再释放块（P3 的
  恢复语义延伸）；崩溃后 od=orphan 遍历与 journal 回放共享同一族路径，无第二套恢复逻辑；
- 三阶段驱逐的"extent 树即待释放清单"设计（P2 的生命周期视角：磁盘结构充当内存之外的
  唯一事实源），保证阶段间崩溃只会延迟释放、不会泄漏或重复释放。

## 4.9 共性安全策略归纳

综合 4.3~4.8 的落地手段，可归纳为四条共性策略（这也是"面向内存安全"标题的落脚点）：

1. **信任边界单点化**：一切磁盘字节只经机制 1 进入内存，一旦进入即为受检类型，后续
   路径不再重复"我假设这块数据合法"（P1+P5 的效果）。
2. **所有权进类型**：写访问权（4.4）、事务成员资格（4.5）、extent 路径（4.6）均由类型/
   RAII 承载，借不到就是编不过——而不是"人类记得不要借"（P2 的效果）。
3. **失败面显式**：先校验后发布（P1）与 unsupported 错误面（P4）合起来保证"失败只发生
   在能安全失败的时点"，已发布状态要么有恢复点、要么属于日志中止语义。
4. **恢复点显式**：提交、检查点、orphan 记录都是显式的持久事件，而非隐含的副作用（P3 的效果）。

**经验判定**：对比 4.5 与 4.6 可见，"能进类型的"是所有权、相位与可表达性（局部、可静态判定）；
"必须留在日志协议的"是提交顺序、revoke 时机与崩溃后可见性（全局、依赖时序）。这一判定准则
在本文所有机制中一致适用，是设计可复制性的要点。

## 4.10 本章小结

本章以"六道关卡 = 六种一致性边界"为纲，说明了关键机制的选取完备性；以
"两个贯穿者 + 纵向流水线 + 组合调度者"说明了机制间的协作关系；并逐机制给出
"机制设计 + 内存安全落实"两条线，最终归纳为四条共性安全策略。第 5 章将在此基础上
设计验证矩阵，检验这些机制在功能正确性、崩溃一致性与性能三个维度上的实际表现。

---

## 附：正文与代码素材索引

| 机制 | 关键代码 | 设计文档 |
|---|---|---|
| 受检解码 | `src/disk/features.rs`、`src/disk/codec.rs`、`src/disk/checksum.rs`、`src/error.rs` | [design.md](./design.md) 受检解码 |
| 缓冲访问权 | `src/buffer/access.rs`、`src/buffer/slot.rs`、`src/buffer/cache.rs`、`src/buffer/io.rs` | 同上 |
| JBD2 事务 | `src/jbd2/{transaction,commit,log,replay,superblock}.rs`、`src/journal.rs` | 同样 |
| extent 路径 | `src/extent/mutate.rs`（`ExtentPath`）、`src/extent/map.rs` | 同样 |
| 分配器 | `src/mballoc.rs`、`src/balloc.rs`、`src/ialloc.rs`、`src/bitmap_allocator/*` | 同样 |
| 名称空间/截断 | `src/namei.rs`、`src/truncate.rs`、`src/orphan.rs`、`src/dir.rs`、`src/dirhash.rs`、`src/xattr.rs` | 同样 |