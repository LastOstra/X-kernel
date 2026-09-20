# KExt4 论文写作大纲

> 定位：中文学术论文 / 学位论文（工程类）
> 核心立意：把传统 ext4 靠 C 编程纪律 + JBD2 日志协议保证的一致性不变量，用 Rust 类型系统、
> RAII 生命周期和显式错误面搬到"编译期 / 接口契约"层。
> 本文档是对第 3 章（总体设计）与第 4 章（关键机制实现）的写作蓝图，重点是两章之间的对应关系
> 与第 4 章机制子节之间的关系，以论证机制选取的完备性（非任意挑选）。

---

## 0. 标题候选与摘要一句话

- 标题：《kext4：面向内存安全的 Rust Ext4 文件系统设计与实现》
- 摘要核心句：本文设计并实现了一个零 `unsafe` 代码的可写 ext4 文件系统核心，将"磁盘格式合法性、
  元数据缓冲所有权、事务生命周期、空间账目一致性"四类不变量分别收敛到独立的机制边界，以类型系统
  表达而非运行期纪律保证。

---

## 1. 章节总览（全文骨架）

| 章 | 标题 | 任务 | 主要素材 |
|---|---|---|---|
| 1 | 引言 | 动机、问题、贡献点（3~4 条） | 生态对比、历史 bug |
| 2 | 相关工作 | 现有 Rust FS / 迁移工具 / Rust-for-Linux | rsext4、Redox、C2Rust 等 |
| 3 | 总体设计 | 设计原则、分层架构、核心对象、范围界定 | [design.md](./design.md)、Cargo.toml |
| 4 | 关键机制实现 | 6 个机制（见 §3），每个含"机制 + 内存安全"两条线 | src/ 各模块 |
| 5 | 测试与验证 | e2fsck 互操作、故障注入、性能对照 | tests/、待补实验 |
| 6 | 结论与展望 | 未做项、N2/N3 路线 | design.md 展望段 |

> 说明：第 4 章原计划"安全方法论"单独成章，现合并进第 4 章每小节做"内存安全落实"线，
> 并在 4.7 收拢为共性策略，回扣标题中的"面向内存安全"。后续若导师/审稿人要求方法论独立，
> 可从 4.7 就地拆章，成本极低。

---

## 2. 第 3 章 总体设计

### 3.1 设计目标与总体原则（本章纲领，第 4 章以索引 P 回指）

- **P1 先校验后发布**：任何 mutation 在首次 metadata 访问前完成格式、目标状态、空间、credits、
  extent 可表达性校验；已发布后的错误视为不变量违例，abort journal，不跨 syscall 回滚。
- **P2 生命周期与所有权显式化**：资源（缓冲访问权、journal credits/成员资格）以 RAII /
  单所有权对象表达，不依赖隐式引用计数与运行期纪律。
- **P3 一致性边界收敛为单一对象**：生产路径唯一 `MountedJournal`，事务 phase 状态机
  （Running → Committing → Checkpoint → Finished）内聚于此，不复制 commit payload。
- **P4 显式 unsupported 错误面**：未实现的磁盘能力通过显式错误暴露，绝不把不完整格式静默
  挂载为可写。
- **P5 核心 forbid unsafe**：`#![forbid(unsafe_code)]`，unsafe 与设备细节留在核心边界之外。

### 3.2 分层架构

```text
KVFS syscall / PageCache
      |
      v
fs/bridges/kext4_vfs   （运行态适配层：VFS 对象生命周期，不持有磁盘不变量）
      |
      v
kext4 核心（本论文对象，零 unsafe）
      |-- Ext4Filesystem（挂载总状态，类比 ext4_sb_info）
      |     `-- MountedJournal（唯一 journal identity）
      `-- 块层抽象 BlockDevice
      v
block::BlockDevice（VirtIO 等真实驱动）
```

### 3.3 核心数据结构与生命周期

- `Ext4Filesystem`：layout / feature 协商 / group descriptors / allocator 状态；
- `MountedJournal`：磁盘 journal superblock、transaction phase、FIFO checkpoint queue；
- `Ext4Inode / Ext4PreparedTruncate / EvictionHandle` 等核心对外的"受检"表面（`Ext4Result` 全错误面）。

### 3.4 与 Linux ext4 的语义对齐与范围界定（对照表）

- 对齐项：`i_disksize` 两阶段语义、legacy orphan list、Orlov 组选择与 flex group、
  delayed allocation（对应 `ext4_inode_info::i_es_tree` / `s_dirtyclusters_counter`）；
- 明确排除：mmap/direct I/O 一致性、freeze/unmount 生命周期、后台 checkpoint worker、
  EA-inode / inline-data 写契约、`EXT4_HUGE_FILE_FL` 块单位记账、ext4 orphan-file 格式。
- 意义:（论文伏笔）范围界定 = 第 5 章验证矩阵的边界，也是"不做的事也显式"与 P4 一致。

---

## 3. 第 4 章 关键机制实现

### 3.1 机制选取准则（先回答"为什么是这六个"）

**选取准则**：把一次文件写操作的路径剖开，它必须依次穿过六道关卡，每一道都守住一种
**独立的一致性不变量 + 生命周期边界**。这六个关卡就是本项目的"关键机制"——
不是按模块清单任选，而是主写路径上不可省略的完备集合：

| # | 关卡（机制） | 守住的一致性边界 | 对应 src 模块 |
|---|---|---|---|
| 1 | 磁盘格式受检解码 | **外部磁盘数据信任边界** | `disk/`、`error.rs`、`types.rs` |
| 2 | 元数据缓冲与访问权 | **缓冲区内存安全边界** | `buffer/` |
| 3 | JBD2 日志事务（贯穿） | **崩溃一致性边界** | `jbd2/`、`journal.rs` |
| 4 | extent 树与 ExtentPath | **逻辑—物理映射一致性边界** | `extent/` |
| 5 | 块与 inode 分配器 | **空间账目一致性边界** | `mballoc.rs`、`balloc.rs`、`ialloc.rs`、`bitmap_allocator/` |
| 6 | 名称空间与 truncate/orphan | **VFS 语义—持久化语义边界** | `namei.rs`、`dir.rs`、`dirhash.rs`、`truncate.rs`、`orphan.rs`、`xattr.rs` |

**剔除项说明**（防止"漏了谁 / 多写了谁"的质疑）：

- `dir` / `dirhash` 是机制 6 的组成设施（HTree 属于 namei 内部），不单列；
- `superblock.rs`（挂载逻辑）、`io.rs`（块 I/O 封装）、`types.rs`（数值类型）是基础设施，
  无独立一致性边界，归入机制 1 与第 3 章架构，不占机制名额；
- 机制 2（缓冲）之上不再单列"PageCache"：PageCache 属于 KVFS/桥接层，不在核心职责内，
  核心只暴露 `AddressSpaceOperations` 接口（见 3.2 的架构边界）。

### 3.2 机制之间的关系（两个"贯穿者" + 一条"纵向流水线"）

把机制画成依赖图比按章节编号更能说明选择逻辑：

```text
                 ┌────────────────────────────────────────────┐
                 │ 机制1 磁盘格式受检解码 (disk/error/types)     │ ← 贯穿者 A：所有读取的前提
                 └────────────────────────────────────────────┘
                                        ⇓ (受检后的内部类型)
┌──────────────┐   ┌──────────────┐   ┌──────────────┐   ┌──────────────┐
│ 机制6 语义层  │ → │ 机制2 缓冲    │ → │ 机制4 extent │ → │ 机制5 分配器  │
│ namei/truncate│   │ buffer 访问权 │   │ ExtentPath   │   │ mballoc/balloc│
└──────────────┘   └──────────────┘   └──────────────┘   └──────────────┘
      ┃    ⇧                               ⇑                    ⇑
      ┗━━━━┷━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┷━━━━━━━━━━━━━━━━━━━━┛
                 ┌────────────────────────────────────────────┐
                 │ 机制3 JBD2 日志事务 (jbd2/journal)           │ ← 贯穿者 B：所有写入的前提
                 └────────────────────────────────────────────┘
```

关系要点（正文中逐条展开）：

- **贯穿者 A（机制 1）**：任何 on-disk 数据进入内存必须经过受检解码（校验和、feature 协商、
  类型转换）。机制 2~6 全部依赖它，因此放在依赖图最上游而非"第一个并列机制"。
- **贯穿者 B（机制 3）**：任何 metadata 修改必须持有 `JournalHandle` 才能获得缓冲写访问权；
  Checkpoint 以 FIFO 形式自成队列。机制 4/5/6 的写入都被它包裹，是它们的**一致性框架**而非又一层数据加工。
- **纵向流水线（机制 2 → 4 → 5，由机制 6 组合调度）**：一次写操作实际的数据流是
  "语义层（6）解析 dirent/inode → 经缓冲（2）读回磁盘块 → 请求分配（5）→ 更新 extent（4）→
  回到事务（3）提交"。插写一个数据块时，4 与 5 是"先分配再映射"的顺序依赖；
  truncate 时反向为"先收缩 extent（4）再释放块（5）"，同一章内展示正反两条路径的复用。
- **机制 6 的组合者角色**：它把 2~5 组装为 VFS 可见操作（create/unlink/rename/truncate/evict），
  并额外承担"持久化恢复点"义务（truncate/orphan 的 forced commit），说明它虽在最上层，
  却是唯一同时触碰"恢复期语义"的机制。

### 3.3 每个子节的统一写作模板

全文统一用同一个二级结构，给审稿人"整齐、自洽"的印象，也保证"机制与安全"两条线不遗漏：

1. **机制设计**：算法 / 结构 / 正确性论证（不涉及语言特性）；
2. **内存安全落实**（差异化内容）：该机制对应的类型化 / RAII / 错误面手段，回指一条
   总体设计原则 P1~P5；
3. （可选）**与 Linux 的对应**：对齐的 Linux 结构或路径，为第 3.4 节买单。

### 3.4 各小节要点（正文素材索引）

- **4.1 磁盘格式的受检解码与校验**（机制 1 ↔ P1/P4/P5）
  分层 codec（`disk/codec.rs`）、compat/incompat/ro-compat 三组独立 `bitflags`
  （`from_bits_retain` 保留未知位）、`ChecksumTarget`、块号新类型包裹（`types.rs`）。
  安全落实点：不受信任的磁盘字节到内部类型的转换全程无 unsafe；未知 feature 显式协商失败。
- **4.2 元数据缓冲区与访问权管理**（机制 2 ↔ P2）★RAII 重头
  `MetadataBuffer / MetadataWriteAccess`、checkpoint 前 home-block 写入、`Ext4MetadataIo`。
  安全落实点：写访问权以 RAII 句柄发放，杜绝"先改 bytes 后记账"的时序漏洞；任何
  buffer 引用无法逃逸到其所属事务之外。
- **4.3 JBD2 日志与事务**（机制 3 ↔ P3；兼 P2）
  `JournalHandle`（仅 credits + metadata/revoke 成员）、`RuntimeTransaction` phase、
  `persist_journal_commit`、`finish_journal_checkpoint`、replay（`scan_journal` +
  `replay_scanned_journal`）、v1/v2 journal 的 revoke feature 升级、clean journal 首 commit 的
  `s_start` 激活时序。
  安全落实点：phase 状态机内聚于 `MountedJournal` 单一对象（P3）；handle 显式 stop 归还
  credits，不引入第二套回滚事务（对齐 Linux JBD2 的 abort 语义）。
- **4.4 extent 树与 ExtentPath**（机制 4 ↔ P2、P1）
  `BlockMapping`（Mapped/Hole/Unwritten 三态）、`ExtentPath` 持有从 root 到叶子每层
  buffer/entry、均衡 split 与空叶 prune、跨叶 range 删除回退全树重写、unwritten 转换。
  安全落实点：路径各层所有权随 path 一起传递，杜绝 parent sidecar 再拷贝引用；
  插入/转换前先验 extent 可表达性（P1），避免运行期才能发现的半成品树。
- **4.5 块与 inode 分配器**（机制 5 ↔ P1/ P3）
  `mballoc`（策略层：order-bucket free-extent cache、goal/partial、Orlov 组选择）→
  `balloc`（记账层：bitmap/group descriptor/superblock 的 journaled 更新）；
  `ialloc` 对称处理 inode 侧。
  安全落实点：分配先在私有副本（bitmap/descriptor/free cache 副本）上完成计算再发布（P1）；
  分配计数与 group descriptor 在同一事务内原子更新（P3），杜绝账目分离。
- **4.6 名称空间修改与 truncate/orphan 恢复**（机制 6 ↔ P1/P3）
  create/mkdir/unlink/rmdir/rename/symlink/硬链接、HTree 插入与 split（`dirhash`）、
  两阶段 `set_len`（prepare → PageCache → finish）、legacy orphan list 的
  nlink>0 中断 truncate 与 nlink==0 最终驱逐、external xattr block 清理顺序。
  安全落实点：全部校验在事务内首次 metadata 访问前完成（P1）；truncate/orphan 强制
  commit 先建立持久化恢复点再释放块（P3 的恢复语义延伸）。
- **4.7 共性安全策略归纳**（纯理论小节，回扣标题）
  把 4.1~4.6 的手段收拢为 4 条：① 信任边界单点（受检解码）；② 所有权进类型（RAII/路径）；
  ③ 失败面显式（先校验后发布 + unsupported 错误面）；④ 恢复点显式（forced commit / orphan）。
  指出"哪些不变量能进类型、哪些必须留在日志协议"的判定经验（§4.4 与 §4.3 对照）。

---

## 4. 第 3 章（总体设计）与第 4 章（关键机制）的对应矩阵

**中心论点**：第 3 章的五条原则不是并列口号，而是第 4 章六个机制各自的"安全侧"——
每个机制恰好是"某条原则在一类一致性边界上的落地"；没有机制超脱于原则之外，也没有原则
悬空无对象。因此两章是**原则 × 边界**的二维展开：

| 总体设计原则（3.1） | 主要落地的机制（4.x） | 落点说明 |
|---|---|---|
| P1 先校验后发布 | 4.1 / 4.4 / 4.5 / 4.6 | 解码域校验、extent 可表达性、分配私有副本、namei 全量预检 |
| P2 生命周期与所有权显式化 | 4.2 / 4.3 / 4.4 | 缓冲写访问权、handle credits、ExtentPath 层的所有权传递 |
| P3 一致性边界收敛为单一对象 | 4.3 / 4.5 / 4.6 | MountedJournal phase、分配原子账目、truncate 持久化恢复点 |
| P4 显式 unsupported 错误面 | 4.1（及 3.4 范围表） | feature 协商、huge_file/inline-data 显式拒绝 |
| P5 核心 forbid unsafe | 贯穿全部机制（4.1~4.6 无一处 unsafe） | 作为统摄前提在 4.7 总述 |

写作建议：在 3.1 末尾放一张本矩阵的精简版，第 4 章每个小节再各自回指（3.1 原则号），
形成双向引用闭环——审稿人可以从任意一条原则追踪到具体机制，反之亦然。

---

## 5. 写作备忘

### 5.1 审稿人可能质疑的点与预案

| 质疑 | 预案 |
|---|---|
| "机制为什么是这六个？" | 用 §3.1 的六道关卡推导：按主写路径剖分得到完备集合，附剔除项说明 |
| "安全靠 `forbid(unsafe)` 是不是把话说满了？" | 强调 unsafe 数量是**结果**不是卖点，卖点是类型/所有权/错误面表达了哪些不变量；核心外 bridge 仍有受限 unsafe 需交代 |
| "和 rsext4 / Redox 有什么区别？" | 可写、日志事务（JBD2 语义）、e2fsprogs 互操作、零 unsafe、范围表 |
| "性能呢？" | 不主打性能；量化"当前挂载级 mutex 串行化"的成本作为安全/性能权衡，同框架内与旧后端对比 |
| "覆盖范围不完整（无 mmap/DIO/freeze）" | 3.4 范围表 + 第 5 章验证边界明示 + 6 结论展望 N2/N3 |

### 5.2 第 5 章（测试与验证）待补证据清单

- [ ] crash-consistency 故障注入矩阵（commit/checkpoint/revoke 窗口拉电 → 恢复 → e2fsck 通过）
- [ ] 真实 Linux 镜像只读/可写挂载流程的截图/脚本化复现（现有 `tests/linux_image.rs` 为基础）
- [ ] 功能对照：与旧 rsext4 后端同用例行为对照
- [ ] 性能基线：顺序/随机读写 + fsync 吞吐（同框架内对比，先避免与 Linux 直接对比）
- [ ] e2fsck 输出作为附录证据

### 5.3 术语一致性提醒

全稿统一使用"受检解码 / 先校验后发布 / 一致性边界 / 贯穿者"四词，避免与"校验和
（checksum）"混用；"handle / credits / checkpoint / revoke"保留英文术语并首次给出中文释义。