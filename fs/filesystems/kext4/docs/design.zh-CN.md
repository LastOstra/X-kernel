# KExt4 — 设计文档

> **翻译说明**
>
> 本文件是 `docs/design.md` 的中文翻译，供中文母语的系统工程师对照源码阅读使用。
> 英文原文为准；若中文译文与英文原文存在歧义或不一致，一律以英文版 `docs/design.md` 为准。
>
> 翻译所依据的源码状态：即英文原文当前描述的状态——N0、N1 阶段已完成，N2 阶段推进中，N3 阶段尚在规划；文档本身未记录具体 commit 号，本译本亦不臆造。
>
> 术语约定：Rust 标识符、函数名、类型名、字段名、文件路径、Cargo feature 名、常量、代码块内容、表格数值与 ASCII 图示均按原文保留、不翻译。专业术语采用「英文术语 + 中文解释」的形式，首次出现时标注英文，后文保持前后一致。

## 单元测试存储所有者

缓冲区测试设备在 mutex 内部保留其原始 `Vec`，不再经过中间的 boxed-slice 转换；访问与故障注入行为保持不变。测试块设备工厂仍将标准 `Box` 传递给 `Gendisk::alloc`，并为这一尚未迁移的驱动契约保留一条范围很窄的单元测试（UT）lint 例外。

## 预分配的 VFS 挂载所有者

`fill_super` 以 NOWAIT 方式预分配 `KBox<Ext4Mount>`，然后将其转移给 `SuperBlock::initialize_with_private`。该路径已经持有新生的（nascent）规范块设备标识与独占认领：所有者分配不得新进入可能等待挂载完成的回收（reclaim）路径。该分配过程中不持有任何挂载状态锁。NOWAIT 是该初始化阶段的一种保守局部策略，并不表示整个 fill 操作是原子的或不可睡眠的。

## 预分配的写回回调所有者

每 inode 的完成 worker 与每批次的 finish 回调都使用 `KBox` 所有者。两条所有者分配路径都使用 NOWAIT：写回提交持有 inode 提交互斥（submission exclusion），worker 初始化还额外持有其初始化互斥锁。这些路径本身是可睡眠任务，但回收（reclaim）可能需要相同的写回资源。NOWAIT 并不使 WorkHandle 的准备工作或整条路径变为原子操作。

worker 准备失败时，被缓存的 handle 保持缺失且可重试。Finish 存储会在移动回调、安装请求或提交 BIO 之前完成预留。预留失败时，调用方先记录错误，随后仍处于局部的 finish 回调被丢弃，并释放或重新置脏（redirty）缓存完成捕获（cache completion capture）。预留成功后在该位置上就地初始化，不再进行另一次分配。既有有序完成（ordered completion）与任务上下文捕获（task-context capture）的释放保持不变。`Ext4Error::Allocation` 通过 `From` 及既有 VFS 转换保留内核错误，包括 NoMemory。

## 共享元数据快照

元数据缓存缓冲区、日志超级块镜像（journal superblock image）以及冻结事务列表（frozen transaction list）都通过 `Arc::from` 将自有的 vector 直接转换为共享切片，不再经过中间的 boxed slice。可变准备阶段仍使用 `Vec`；已发布的快照保留其原有的 `Arc` 所有权与生命周期。元数据更新在事务校验、复制与发布的全过程中始终持有内容锁（contents lock）。

## 测试布局

Guest 单元测试、组件测试与恢复测试位于 `ut-tests/` 下，目录结构镜像其所属源码模块。共享的故障设备（fault device）与超级块夹具（fixture）也放在那里。`unittest::path_mod_test!` 保留对私有实现的访问能力，同时不会把这些内核夹具变成 Cargo host 集成测试。

## 定位

`fs/filesystems/kext4` 是 X-Kernel 的 ext4 文件系统实现。它同时拥有 KVFS 操作对象与私有的 ext4 算法，负责磁盘格式解析、元数据校验和、JBD2 恢复与事务、extent、分配器、truncate/orphan、命名空间变更、xattr，以及有序数据写回（ordered-data writeback）。运行时不再存在 `kext4_vfs` 桥接 crate，也不再有独立的 superblock/inode 包装层。

磁盘超级块的 compat、incompat 与 ro-compat 特性字段，各自用一个独立的 `bitflags` 类型表示。解码使用 `from_bits_retain` 保留未知的磁盘位，避免把不同特性类中数值相同的位混为一谈，并确保挂载协商仍能报告原始的不支持位。

当前的 `Ext4SbInfo` 挂载状态同时发布读取 API 与变更 API，类型系统尚未区分只读的 legacy 块映射挂载。因此挂载协商要求超级块启用 `EXT4_FEATURE_INCOMPAT_EXTENTS`：整盘为 `^extents` 格式时，会在恢复或 root 发布之前返回 `Unsupported(NonExtentFilesystem)`。单个 legacy 普通 inode 在其所有映射都能放入十二个直接槽位、且所有间接根都为零时，支持变更。`extent/legacy_mutate.rs` 负责校验指针并管理截断/释放；`file/legacy.rs` 准备自有的异步写，并以零填充、配额与 i_blocks 记账的方式发布成功的直接槽位。间接树保持只读；试图置脏超出直接槽位的操作会在复制数据之前失败。legacy 的 fallocate 仍不支持。

`extent/migrate.rs` 实现 `FS_IOC_SETFLAGS` 的映射格式转换。清除 `EXT4_EXTENTS_FL` 遵循 Linux 的简单反向迁移（reverse-migration）范围：extent 根为空，或只有一个已初始化的内联 extent 且其结束位置在第十二个槽位之前，并且文件系统块地址能放入 32 位指针。由于不支持间接分配，可见文件大小也必须能容纳在十二个文件系统块之内，包括 extent 根为空的情形。逻辑偏移被保留，包括前导空洞（leading hole）。启用 extent 时，会把直接指针压缩为至多四段内联的已初始化 run。其他形态会失败，且不改变 inode 元数据。两种转换都会排空写回（drain writeback），并在 KVFS 数据保护与失效保护（invalidate protection）下撤销已映射的 PTE，然后在同一个日志项中记录 flags 与根，而不移动 payload 块。直接写、truncate 与 orphan 清理沿用现有的 journal 与 quota 所有者。

## 背景

KExt4 是 X-Kernel 唯一的 ext4 后端。它维护经过检查（checked）的 Rust 代码、显式特性协商（feature negotiation）、日志化的元数据更新，以及与 e2fsprogs/e2fsck 的互操作性。`KFEAT_FS_EXT4` 将 KExt4 直接链接进运行时，不经过桥接层，也不经过实现选择层。N0 已完成 KVFS 单一常驻 inode 标识、属性缓存、两阶段 truncate，以及 open-unlink/final-evict 基线。N1 已建立持久日志（persistent journal）与挂载/日志生命周期边界；N2 接着建立带缓冲的并发执行框架；N3 再集中补齐崩溃恢复、错误观测（error observation）以及卸载/冻结（unmount/freeze）。

## 范围

主要源文件：

```text
fs/filesystems/kext4/
├── src/lib.rs
├── src/vfs.rs
├── src/superblock.rs
├── src/journal.rs
├── src/jbd2/
├── src/buffer/
├── src/extent/
├── src/balloc.rs
├── src/ialloc.rs
├── src/mballoc.rs
├── src/prealloc_space.rs
├── src/falloc.rs
├── src/file.rs
├── src/truncate.rs
├── src/orphan.rs
├── src/namei.rs
├── src/dir.rs
├── src/dirhash.rs
└── src/xattr.rs
```

## 架构

`Ext4AllocationRequest` 借用其所属的 `Ext4Inode`，并把文件逻辑位置带入多块分配（multiblock allocation）。显式的物理目标（physical goal）决定起始块组；没有目标时，数据分配从 inode 所在块组开始，元数据分配从块组 0 开始。该请求不额外缓存一个局部性块组（locality group）。目录、extent 树与 xattr 的分配及其对应的释放路径，都会收到其实际所有者。块组位图原语（group bitmap primitive）负责更新物理分配与空闲空间计数；inode 入口点保留所有权边界。预分配索引（preallocation index）在调用之后仍持有 inode 的强引用，并在分配前检查该引用所标识的对象与请求借用的对象相同。

`fill_super` 在唯一的 `Ext4SbInfo` 上调用 `prepare_recovery`，重放日志，刷新磁盘镜像、目录哈希策略、文件大小上限与受保护块范围，然后固定 VFS 挂载能力并安装 `Ext4Mount`。随后 `finish_recovery` 通过已安装的所有者清理 orphan，再创建 root inode 并发布根目录。日志重放、orphan 清理与正常操作沿用同一 mount 与 journal 所有者。各阶段传递既有的日志重放证据，不引入持久化的阶段字段。干净文件系统不执行恢复写。显式的设备恢复测试入口使用这同一套算法。

恢复刷新会读取并校验一份超级块镜像，检查其 journal 后端标识（journal backing identity），并在安装镜像与分配器计数器之前推导目录哈希策略。随后重建文件大小上限与受保护范围。普通的检查点重载（checkpoint reload）使用相同的读取/校验与分配器重载算法，同时保留既有的挂载镜像与哈希策略。

`build_system_zones` 根据文件系统几何（geometry）与已挂载 journal 的物理 extent，推导出完整的受保护块索引。初始挂载保留用于校验后端 inode 的元数据索引，并用 journal 范围补全它。恢复则通过同一套受检查的插入路径构建一份全新的替换索引。范围始终保持有序且不重叠，相邻范围只有在所有者相同时才合并。之前推导出的索引不作为恢复重建的输入。刷新在为其既有物理映射分配所有者之前，也会拒绝已加载 journal 的后端标识发生变化。

```text
KVFS syscall / PageCache
    |
    v
fs/filesystems/kext4
    |-- Ext4SuperOperations (static KVFS s_op, no mount identity)
    |-- Ext4AddressSpaceOperations (static KVFS a_ops, no inode identity)
    |-- Ext4Mount { RwLock<Ext4SbInfo> } (the sole ext4 s_fs_info object)
    |-- layout / feature negotiation / device
    |-- HTree hash_unsigned mount policy
    |-- metadata buffer / checksum validation
    |-- group descriptors / allocator state
    |     |-- per-group free-extent cache
    |     |-- orphan head and RECOVER/ORPHAN_PRESENT bits
    |     `-- speculative prealloc space two-sided index (inode logical map + group twin table)
    |-- MountedJournal (similar to journal_t)
    |     |-- internal journal mapping / on-disk superblock
    |     |-- transaction state
    |     |     `-- one object: Running -> Committing -> Checkpoint -> Finished
    |     `-- FIFO checkpoint queue / runtime head-tail state
    |-- delayed-allocation mount aggregate
    `-- extent / orphan / namei / xattr / truncate algorithms
           ^
           `-- borrow Ext4Inode private state composed in the VFS inode
    v
block::BlockDevice
```

核心变更路径通过 `JournalHandle` 进入事务：先通过缓冲区层获取元数据的创建/写访问，再修改元数据字节与内存中的布局状态。在生产路径上，`MountedJournal` 是唯一的 journal 标识：它拥有磁盘超级块、环形运行时状态（ring runtime state）与事务状态。单个事务对象依次经历 Running、Committing、Checkpoint 与 Finished 阶段；FIFO 队列中只保存该对象本身，持久化证据属于其 Checkpoint 阶段，既没有提交 payload 的副本，也不存在指回其他协调者的引用。普通变更不负责同步完成 home-block 检查点（home-block checkpoint）。

## 整块文件读取与缓存提交

`Ext4SbInfo::read_inode_bytes` 按映射 run 读取文件。仅当映射已初始化、文件偏移位于文件系统块边界、且该段长度是块的整数倍时，目标切片才会由调用方直接交给 `FilesystemDevice::read_blocks`；这样就省去了为该段分配一个临时零初始化 `Vec` 以及一次回拷贝。目标切片可以起始于任意字节地址；`BlockDevice` 的同步读写会把该范围直接交给 Bio，由后端与既有 DMA 能力层共同解决设备地址对齐、连续性、映射与 cache 维护（cache maintenance）要求。同步调用只有在设备访问完成后才返回，通用层不会复制整个块缓冲区。ext4 不保存设备对齐常量或驱动列表，也不为设备地址要求创建额外的回退缓冲区。`FilesystemDevice` 校验文件系统边界与缓冲区长度，然后把文件系统块直接换算为 512 字节扇区。队列几何、在线介质边界（live media bounds）与只读策略由 block core 检查；不缓存任何设备几何。部分块（partial block）仍需要暂存（staging）以提取文件范围，这与设备地址要求无关；驱动 DMA/bounce 缓冲区的所有权协议保持不变，所以这并非端到端零拷贝。

部分的首块与尾块继续使用暂存缓冲区；空洞与未写入 extent（unwritten extent）仍只做零填充，返回长度仍受 inode EOF 上限约束。当 `read_at` 返回错误时，目标缓冲区可能已被后端修改，其前缀不得被视为成功读取。KExt4 的 `read_folio` 与 readahead 共享 `vfs/read.rs`：块映射在核心读保护（core read guard）下完成 run，随后 `FolioRead` 所有者直接移入 bio。物理相邻的页会一起提交，且不等待数据 I/O。完成时恢复原始 token，对采样 EOF 之后的字节清零，并在解锁之前发布整页结果；完成过程不获取 inode、mapping 或核心锁。空洞与未写入 extent 直接清零。对于 1/2 KiB 文件系统块，碎片化的页以及紧跟空洞之后的数据，会在最大物理 run 边界处把初始化拆分为互不相交的 `FolioReadPart` 所有者。相邻的已映射块共享同一个 part 与同一个 bio，而连续的空洞/未写入块共享同一个清零 part。一个逻辑空洞或物理不连续都会终止一个数据 run；跨空洞的物理相邻不能合并目标。提交从不等待数据 I/O。最后一个 part 释放页锁；只有所有 part 都成功，才发布 uptodate。这种临时收敛状态只存在于拆分读取（split read）中，并非每个 folio 都有。各所有权层对应 Linux `fs/ext4/readpage.c` 的 `ext4_mpage_readpages`/`mpage_end_io` 与 `fs/buffer.c` 的 `block_read_full_folio`/`end_buffer_async_read`：ext4 负责块映射与 bio 提交；通用缓存负责不相交的初始化与整 folio 发布。Linux 的碎片化回退逐个提交 buffer head；本路径在提交前合并相邻范围，同时保留上述完成职责。对于这些整 folio 读取，消费 token 取代了持久的 buffer-head 读标志与最终完成扫描。大于 4 KiB 缓存页的文件系统块仍保留同步的部分块读取器（partial-block reader）。元数据与符号链接读取也保持同步。失败的页保持 non-uptodate，直到按需重试（demand retry）将其完全初始化。

`ext4_truncate_drains_fragmented_readahead_before_freeing_blocks` 使用可写的 1/2 KiB ext4 分配器/日志夹具以及真实的 VFS truncate 入口。按需读取在自身 bio 完成后返回，而两条碎片化 readahead run 都被测试设备保留。在收缩（shrink）发布 i_size 并阻塞于该 folio 之后，extent 映射与空闲块计数都保持不变，即使在第一个 part 失败后也是如此。只有最终完成（final completion）才允许释放块。随后再增长（regrowth）会校验被保留的 17 字节前缀与清零的尾部。该会合点（rendezvous）观测任务状态与被持有的 bio；它没有时钟阈值，也没有固定的 yield 次数。

`file/read_tests.rs` 使用 1/2/4 KiB 文件系统块与 512 B/4 KiB 设备块的组合，覆盖对齐的直接读取、非对齐切片回退、短缓冲区、空洞、未写入 extent，以及非零 17 字节 EOF 尾部块；mock 同样会拒绝非 4 字节对齐的底层传输，但它被置于生产块适配器之后；非对齐调用仍必须成功且内容正确，且设备 bounce 不得把失败块的暂存内容拷贝回调用方。`vfs/read_tests.rs` 会让一次真实的 ext4 后端读取先修改 17 字节前缀，然后持续返回 I/O 错误，以此验证：单个页始终保持 non-uptodate；批量 readahead 不会发布此前缀；缓冲读取不会拷贝失败内容；完整重试之后数据与 EOF 零填充都正确。可写日志夹具还额外验证失败读取之后的部分缓冲写：当读错误持续存在时，写不得推进；成功的重试必须先完整读入该页，然后只修改指定字节，且回读保留其余数据，因此失败的前缀绝不会变成有效的脏数据。

## 调用约束 / 执行上下文

KExt4 核心 API 可能执行块设备 I/O、内存分配、JBD2 事务、检查点与设备 flush，因此它是任务上下文（task-context）API：允许阻塞，且不得从中断上下文调用。它也不适合在早期启动阶段调用，即块设备、分配器与 journal 状态尚不可用之时。

ext4 的规范 `FileSystemType` 由本 crate 的 initcall 注册。`get_tree_bdev` 先针对该静态类型对象与规范 `BlockDevice` 应用 Linux `sget_dev()` 语义，取得设备独占认领，并分配一个新生的（nascent）KVFS `SuperBlock`；`fill_super` 只负责填充这个已存在的对象，不接收也不复制 `s_type`、设备或 flags 标识。具有相同标识的既有实例会由 VFS 复用；fill 失败时，VFS 释放认领并唤醒等待者。

KVFS 保存静态的 `Ext4SuperOperations` 表以及每超级块的 `Ext4Mount`，对应 Linux 的 `s_op` 与 `s_fs_info`。挂载对象在 `RwLock` 下持有核心状态，并与各同步路径共享其 `Ext4Storage`。只读调用取共享访问。更新超级块与块组元数据的变更，先经过变更准入（mutation admission），再取独占状态访问。delalloc 聚合量有自己的 mutex，预留变更可以取共享挂载访问。KVFS 拥有 inode 标识、AddressSpace 与打开文件生命周期。由 VFS inode 组合持有的 ext4 私有状态，由每 inode 的 `RwLock<Ext4InodeState>` 保护，覆盖磁盘元数据工作状态与延迟分配 extent：只读路径（`size`/`stat`/`metadata_snapshot`/delalloc 查询）通过 `with_state` 以读保护进入共享模式，变更通过 `update_state` 以写保护取独占访问；常驻生命周期完全归 KVFS 所有。调用方不得假设分配器或 journal 已经支持按块组并行修改。文件的可写打开计数由 KVFS `VfsInode` 拥有，kext4 只在 release 回调中读取它。

所有普通文件/符号链接映射共享同一个静态 `Ext4AddressSpaceOperations`。aops 回调从 `mapping->host` 取得唯一的 `VfsInode`，再借用其中的 `Ext4Inode` 私有组件；`Ext4Inode` 不再兼任 aops 对象，因此不存在需要保持一致的两份 inode 标识。

分配器可变状态（每块组可变描述符字段、每块组空闲 extent 缓存、全局空闲块/空闲 inode/目录 inode 计数器、orphan 头，以及 `RECOVER` 与 `ORPHAN_PRESENT` 位）由 `Ext4SbInfo` 内的 `Mutex<AllocatorState>` 保护；挂载范围的延迟分配总量刻意置于该锁之外，由独立的 `delalloc_reserved_blocks: Mutex<u64>` 保护，对应 Linux `s_dirtyclusters_counter`（一个 per-CPU 原子计数器）的独立更新域——reserve/release 只与其他 delalloc 修改串行化，不阻塞全局块组分配。静态几何不在该锁下改变：`layout` 与 `group_geometry` 保留已校验的挂载几何。元数据重载在重建可变计数器之前，会用该几何校验解码后的超级块。只有恢复刷新才会替换挂载镜像与哈希策略。每块组地址（块/inode 位图、inode 表）只保存在挂载时冻结的一维表 `group_geometry` 中——`AllocatorState` 的每块组条目（`GroupMutableState`）只镜像计数器、flags 与位图校验和等可变字段，刻意不包含地址字段，因此地址只有一个读取来源，对应 Linux `ext4_get_group_desc(..., NULL)` 无锁读取静态地址字段，而 inode 表定位等热路径依赖这种无锁读取。日志重放可能重写描述符块，因此 `reload_mutable_metadata_state` 在重放后重新解码并校验描述符表：计数器等可变字段照常重建，而当某个地址字段与冻结表不同时，它采用 fail-closed 策略拒绝（KExt4 支持的操作从不将地址变更写入日志，所以地址变化意味着损坏或不支持的特性），以防止冻结几何与重载状态发生偏离、进而操作错误的位图/inode 表。在取锁之前，balloc/ialloc 入口先完成冻结几何解析与元数据缓存预热（`prefetch_metadata_blocks`）；冷缓存设备读取在锁外完成，失败也在锁外返回，因此分配器整体不会被串行化（对应 Linux 先读取位图缓冲区、再 `ext4_lock_group`）；返回的 `MetadataBuffer` 集合会保留到分配器 guard 释放之后，同时钉住（pin）不可变字节与槽位标识，使回收无法在预取与重读之间重建该槽位。权威快照会在锁下重读，预热结果从不作为权威数据使用。balloc/ialloc 的每块组分配/释放入口（`*_in_group`）整体是一个临界区：从读取块组描述符、对位图缓冲区做读-改-写、到 journal 写访问发布内存状态，整个过程一直持锁，因此入口绝不会从同一份位图快照中两次选中同一个块/同一个 inode，也绝不会丢失计数器更新——对应 Linux 块组锁语义「锁窗口覆盖分配决策与位图更新」。多块组扫描入口（`allocate_blocks_for_write()` / `allocate_inode_with_name()`）不是一个单一临界区：扫描循环对每个块组用短锁窥视 hint 并立即释放，然后在每次尝试时于 `*_in_group` 中重新取锁；由于锁不可重入，扫描循环在调用 `*_in_group` 时不得持锁，目标选择与分配不是一次原子操作，跨块组竞争由 `*_in_group` 锁内的复检覆盖。delalloc 总量更新在其自身的小锁下是一个单一临界区，因此读-改-写不会丢失计数；预算准入检查与累加在同一临界区内完成（分配器锁读取空闲块 + delalloc 锁读取并累加，锁序固定为分配器 → delalloc），check-then-act 在同一快照上原子完成，因此不存在并发超额预留窗口，也不依赖桥接层挂载级写锁的外部串行化；该临界区是有界的（只读取计数器并执行一次加法），与 Linux 直接原子累加 percpu 计数器的近似记账相比，保持了精确语义。

锁序固定为 `Ext4Mount` 挂载级锁 → 分配器锁 → delalloc 锁 / prealloc 映射叶锁 → 元数据缓冲区 / journal 内部锁，禁止反向等待。delalloc 总量锁与每 inode prealloc 映射叶锁都是分配器锁之下的独立叶子锁，彼此从不嵌套：前者只保护挂载范围计数器，后者只保护单个文件的逻辑范围表；`update` 闭包在分配器临界区内获取并释放该叶锁，且不再获取其他锁；当块组侧丢弃需要锁定某个外部所有者的映射时，也按同一顺序取锁，因此 prealloc 操作不会与 inode 状态锁形成 ABBA。持有分配器锁时，不得调用任何会重新获取该锁的路径：这一禁令不仅覆盖公共入口点，也覆盖取锁的访问器（`groups()`/`free_blocks_count()`/`free_inodes_count()`/`needs_recovery()`/`has_orphan_present()`），因为 guard 内部是直接访问锁保护的字段；ENOSPC 重试阀（`discard_preallocs_for_space()`）同样受此禁令约束：它自己会取分配器锁，因此只能放在扫描循环的锁定区段之外；inode 查找等几何计算读取冻结的 `group_geometry` 表（无锁），持有锁的分配路径使用无锁的 `*_in_group` 变体（锁不可重入，ksync 在同任务重入时会直接 panic）。delalloc 锁是一个独立的 `Mutex<u64>`，delalloc 路径只锁它，在读取空闲块时按上述锁序先取分配器短锁。对齐目标仍是 Linux 的每块组自旋锁 + percpu 计数器：当前的单锁是过渡形态，且临界区有界（单块组位图扫描 + 对已缓存元数据做内存读-改-写 + journal 发布；阻塞性设备读取已预热并移出锁外，只有地址依赖分配结果的 inode 表块仍在锁下读取）；后续将按块组细化，使不同块组中的分配能够恢复并行执行（Linux `ext4_lock_group` 的锁窗口 = 单块组扫描，绝不跨块组持锁）。

这套挂载级读写锁是过渡实现，不是长期的调用契约。N1 已将磁盘 journal、事务引擎与检查点队列纳入同一 `MountedJournal` 生命周期边界；元数据、分配器、设备与几何仍由 `Ext4SbInfo` 挂载状态持有，对应 Linux `ext4_sb_info` 的聚合角色。N2 将根据真实执行者建立 journal 锁、每 inode 锁、元数据缓冲区锁与每块组锁，替代挂载范围的全局串行化。N2 每块组锁的验收标准是：锁窗口内不得包含阻塞 I/O。位图/描述符在锁外预取（对齐 Linux 先读位图缓冲区、再调用 `ext4_lock_group`），脏元数据的发布移出锁外（对齐 Linux 仅在 `ext4_unlock_group` 之后调用 `ext4_handle_dirty_metadata`），锁窗口内只保留纯内存位操作与计数器更新；把发布移出锁外必须伴随在锁下的重新校验以及失败重试，防止并发地观测到陈旧位图。在 N2 完成之前，禁止向分配器锁临界区添加新的阻塞 I/O 或新的取锁调用。所有这些路径仍属于可阻塞的任务上下文，不能从中断上下文调用。

挂载先解码主超级块，得到经过结构与元数据校验和验证的磁盘状态，然后由 `Ext4SbInfo::open()` 执行特性协商；对 non-extent 等运行时能力的拒绝发生在布局、日志恢复与 VFS root 发布之前，但它不得优先于校验和失败，从而改变错误语义。恢复重放之后重载可变超级块时，会再次执行相同的挂载能力校验。只更新超级块计数器、恢复位或 orphan 头的磁盘辅助函数（on-disk helper）复用格式解码器，不携带挂载策略。

## 状态机

### VFS 常驻 inode 与 ext4 私有状态

```text
KVFS SuperBlock::get_or_try_init_inode(ino)
  -> absent: reserve New, decode one Ext4Inode private state, publish Live VfsInode
  -> New: wait for initialization
  -> Live: return the existing VfsInode
  -> Freeing: wait for final eviction, then retry

absent -> New -> Live -> Freeing -> absent
```

`VfsInode`/`AddressSpace` 是唯一的常驻标识，其状态层级对应 Linux `struct inode` 的 `I_NEW`、普通可用状态与 `I_FREEING`。KVFS 范围的 `(SuperBlock, ino)` 表先认领 `New` 槽位，然后让唯一初始化者解码 `RawInode` 并构造唯一的 `Ext4Inode` 私有组件；如果初始化失败，槽位被撤销并唤醒等待者。当最后一个 VFS 引用进入 drop 时，KVFS 先发布 `Freeing`，再调用文件系统驱逐钩子（eviction hook）；对同一编号的查找会等待清理完成后再重新查找，因此该竞争不会以 `EINVAL` 或 `ESTALE` 暴露。

`RawInode` 只是经过校验的磁盘表示。`Ext4Inode` 对应嵌入 Linux `struct inode` 内的 `ext4_inode_info` 私有部分：它没有 inode 编号缓存、常驻生命周期或驱逐引用计数。普通查找只允许 KVFS `New` 槽位的所有者从磁盘构造该状态；unlink、rmdir、link 与 rename 必须传入 VFS 已经持有的子级/被移动/被替换私有状态，核心不会按编号重新解码一个存活 inode。恢复流程在挂载/VFS 标识发布之前，可以构造临时状态来处理 orphan。

元数据变更先暂存/发布 journal 缓冲区，然后在同一个 inode 组件中发布结果。该组件同时携带 KVFS 通过 `InodeAttributeOperations` 访问的通用字段，以及 `i_disksize`、extent 根、ext4 flags、xattr 块等 ext4 私有字段；这对应 Linux `ext4_inode_info` 内嵌 `struct inode`，而不是两份属性缓存副本。在有序写回之前，`i_size` 可能领先于 `i_disksize`；二者是 Linux 本就拥有的两个不同字段。kext4 的 KVFS 层不再执行变更后的元数据快照写回，也不创建备用常驻包装器或按 inode 编号重载存活状态。普通文件的元数据发布只提交 `i_disksize` 等 ext4 状态，不得以旧的 `i_size == i_disksize` 为由修改 `i_size`；后者只由 VFS 在 PageCache 排序点通过 `write_end_set_size()` 或 `truncate_setsize()` 发布。对于长度由 ext4 算法直接改变的对象（如目录与符号链接），可见长度会在相应的元数据变更中显式发布。

`i_size` 是通用 inode 属性，而 `i_disksize`、extent 根与 extent 状态证明（extent-status proof）是 ext4 私有映射状态；它们组合在同一对象中，并不意味着对它们的单值读取必须使用同一把锁。唯一的 `i_size` 存储在 `Ext4Inode::visible_size: AtomicU64` 中，是从 `Ext4InodeState` 移出而非复制；`InodeAttributeOperations` 直接访问该字段，不创建额外属性对象或影子缓存。所有受支持架构均为 64 位，这对应 Linux `include/linux/fs.h` 的 `i_size_read()` acquire 载入与 `i_size_write()` release 存储：缓存命中的 EOF 读取不取 ext4 inode 状态锁；看到一次大小发布的读者，也会看到该发布之前所做的相关修改。这种单值读取不保证长度随后不再变化，也不钉住块映射。

大小发布继续持有 inode 状态写锁，使收缩时的 extent 证明清除与新 EOF 对映射读者而言不可分割；`sizes()`、`stat()` 与 extent 状态覆写证明（overwrite proof）都在该锁下采样大小，排除大小与映射状态的并发发布。`sizes()` 只保证采样期间不存在这两类写者，并不把 `i_size` 与 `i_disksize` 的不同发布阶段合并为一个事务；二者在写回/truncate 期间可能不同。这把锁是当前 ext4 状态的同步实现，通用 `i_size` 单值读取不得依赖它。

`kind` 在加载 inode（iget）时从磁盘 `i_mode` 解码一次，并存储为之后永不改变的普通 `Ext4Inode` 字段。原始 `i_flags` 只有一份常驻副本，即 `Ext4Inode` 原子字段；它与 `kind` 一同解码，且从不存入常驻元数据。普通 flags 发布者拒绝映射格式变更。`update_inode_mapping_metadata` 是格式转换的发布边界：它在同一日志项中暂存 flags/根，并在 inode 状态写锁下发布二者，同时清除映射证明。映射遍历者在该锁下采样二者。无锁格式判定需要外层 KVFS 数据/失效保护或挂载保护；迁移会排除并排空这些使用者。

磁盘 `i_mode` 也以同样方式拆分，而不是保留一份完整的常驻副本：类型位只存在于不可变的 `kind` 中，权限/特殊位（`i_mode & 0o7777`）存在于 `permissions` 原子字段中。`mode()` 在 stat 与编码边界处把二者组合成完整的 16 位 `i_mode`；`set_permission` 只以 release 存储发布权限位，并屏蔽任何类型位，因此无法改变类型。chmod setattr 路径先发布新的磁盘 mode，再用相同的值调用 `set_permission`，使磁盘与常驻权限位保持同步。这移除了旧有的 `metadata.mode` 副本（其类型位与 `kind` 重复）；类型不变量现在成为构造期事实（由 `from_raw` 解码一次，之后永不重写），而不是调试断言。Linux 将类型与权限保存在单一的 `inode->i_mode` 中，并用 `S_IS*` 测试类型；这种拆分是一种等价映射：类型是被冻结的分类器，权限位掩码是可变的组成部分。

`InodeAttributeOperations::flags()` 返回的 VFS `NodeFlags` 不被缓存：`node_flags()` 在每次读取时从原始 `flags` 原子字段重新推导磁盘投影位（immutable / append-only / no-atime），并加上仅运行时的 `NO_QUOTA`。`NO_QUOTA` 存在于其自身的 `no_quota` 原子字段中（对应 Linux `S_NOQUOTA`），可独立置位或清除，且从不从磁盘投影。按读推导使 VFS 视图与 `flags` 保持一致，无需第二份常驻副本，也不存在跨原子字段的同步窗口。

extent 状态证明树额外跟踪连续的已写入前缀 `[0, covered_prefix_end)`；随着前缀增长，inode 会原子地发布 `initialized_extent_end`（以字节为单位）。完全落在该前缀内的 delalloc 预留会立即返回，不取 inode 状态写锁——慢路径只会重新证明同一范围并以相同方式返回。因容量驱逐而丢失证明不会撤回已发布的前缀（映射未变）；只有显式的证明失效（收缩 truncate、元数据发布期间的映射变更、extent 变更后的 `invalidate_extent_status`）才会重置前缀，且只能通过受保护的 `clear_extent_proofs`。

前缀在 inode 状态写锁下发布与清除，但在预留快路径上无锁读取。清除在任何有意义的顺序中都胜出：extent 变更在重写树之前清除前缀（`begin_extent_mutation`），收缩或 inode 表块/磁盘大小变更则在持有同一写锁时清除它。因此，载入旧值的读者是在映射改变之前、前缀仍然有效时完成的；在清除之后载入的读者会看到零并走慢路径。快路径刻意跳过慢路径的 delalloc 记账自检（`reserved_data_blocks > delalloc_reserved_blocks`），该自检仍然守护前缀之外的每个范围。

上层 inode 数据锁对应 Linux `i_rwsem` 对大小事务的串行化；truncate 还额外持有映射失效独占锁。`write_end_set_size()` 在页内容就绪之后发布增长，而 `truncate_setsize()` 按「发布大小 → PTE unmap → PageCache 调整大小 → 再次 unmap」的顺序执行，之后才释放后端块。原子字段只提供单值发布与内存可见性，并不提供这些事务或失效互斥，也不改变「普通文件后端元数据/写回只发布 `i_disksize`」这一职责。

### 元数据事务

```text
join or create the running transaction, and reserve credits
  -> obtain metadata create/write access
  -> modify metadata bytes and in-memory counters
  -> complete ordered-data dependency
  -> freeze the transaction based on credits, age, space, or explicit sync
  -> before the first journal write, activate the clean journal into a recoverable state
  -> persist the journal commit
  -> advance checkpoint / journal tail independently
```

含义：

1. handle 加入挂载范围的运行中事务，并根据变更类型预留日志信用；事务引擎在挂载时固定信用上限，`begin()` 与在途扩展（in-flight extension）都按同一上限校验，因此调用方无法传入不同的上限来绕过该约束。
2. 每个被修改的元数据块都通过缓冲区层记录 undo/写访问。
3. 元数据字节与内存计数器在同一事务内更新。
4. 有序数据在使其可达的元数据提交之前完成。
5. 一次提交只冻结并持久化对应的事务，随后允许出现新的运行中事务。
6. 检查点独立地写入 home block；`fsync`、`syncfs`、卸载与日志空间压力按各自的持久性意图等待相关状态。

在当前实现中，挂载持有单个 `MountedJournal`，日志序列号、单一事务阶段状态与检查点完成水位（checkpoint completion watermark）不再在每次变更时重建。磁盘日志可以从运行时追加头（append head）开始连续追加多个已提交事务：活动日志超级块只持久化指向最旧未检查点事务的 sequence/start；`s_head` 是干净/卸载信息，在活动期间不被视为运行时头。下一个追加位置由最近一次已持久化的提交连同内存挂载状态决定。FIFO 检查点只推进尾部，且仅当最后一个事务完成时，才把 start 清零、写入干净头并清除 ext4 `needs_recovery` 标志。环形空间计算始终保留一个空块，以免头追上尾、覆盖仍可重放的描述符。干净日志的首次提交先持久化并 flush 一个非零 `s_start`，然后才写入描述符/数据/提交块；因此，如果在激活与提交块之间断电，恢复会把该日志识别为活动状态并忽略未完成的事务，而不是错误地当作日志为空而跳过扫描。

同步提交把描述符块、数据块、revoke 块与提交块聚合为一个不超过 128 KiB 的有界写批次；批次会在日志环回绕（journal ring wrap）处以及内部日志物理不连续的 extent 处切分，并且绝不跨越非连续的磁盘映射，以减少请求数量。挂载时校验过的完整日志超级块块镜像由 `JournalSuperblock` 缓存；后续 sequence/start/feature 更新都从该镜像生成并再次解码，因此提交热路径不再重读日志块 0。干净日志激活 flush 与事务最终持久性 flush 仍是两个独立边界；只有当提交已经完成其最终 flush 时，`sync_inode` 才会省略紧随其后的冗余设备 flush，而不涉及元数据事务的映射数据覆写仍然显式 flush。

当 ext4 恢复特性被置位时，只更新磁盘恢复证据与内存特性状态；不再用尚未检查点的旧 home-block 超级块覆盖较新的内存分配器计数器。真实的 Linux ext4 镜像回归覆盖已提交事务扫描、最终干净状态与 e2fsck；组件测试进一步验证：共享元数据的两个事务在批量检查点之后保留最新版本，以及 home/tail 屏障被合并。若某事务包含主超级块，持久化路径会把恢复特性同时并入日志记录与该事务的冻结检查点镜像；因此，当较旧的检查点完成而较晚的提交仍待处理时，磁盘上的 `needs_recovery` 不会被错误清除。该标志仅在日志尾部真正为空之后才单独清除。

普通变更在 handle 内部决定成功或失败，并可与后续变更共享同一个运行中事务。在新 handle 加入之前，以约三分之一日志容量（由日志格式开销推导）作为普通事务上限；handle stop 会归还未使用的信用，因此未结信用（outstanding credits）表达事务实际仍占用的容量。普通提交不再由固定的操作数或「半个日志」触发。home-block 检查点仍留在 FIFO 队列中；`syncfs` 与 KVFS 卸载写回先提交当前运行中事务，再排空所有待处理检查点；普通挂载在 dentry 驱逐之后再次运行同一同步路径，以覆盖最终 inode 驱逐所产生的新元数据。正常提交直接检查 running/committing 槽位，只有针对旧的待处理事务的重试才扫描 FIFO，因此每次提交无需承担与积压长度成正比的开销。

检查点 worker 在日志持久化执行锁下执行两类工作：显式同步会为整个队列拍摄快照并排空它；当追加返回 `JournalBusy` 时，它选择能达到空间目标的最短连续前缀。设 `A` 为当前冻结事务实际需要的描述符、元数据、revoke 与提交块数，`B` 为挂载事务信用上限对应的最坏情况日志开销，`C` 为可用环形块总数；于是回收目标为 `min(C - 1, A + B)` 个可写日志块；物理空闲空间必须严格大于该目标，同时仍保留一个空块。每个信用至多拥有一个元数据块或一条 revoke 记录；若一个描述符持有 `D` 个 tag、信用上限为 `L`，则 `B = L + ceil(L / D) + 1`。若元数据块数为 `m`、revoke 记录数为 `r`、每个 revoke 块的容量为 `R`，则信用记账保证 `m + r <= L`，格式容量校验保证 `D >= 1` 且 `R >= 1`。因此实际编码开销满足：

```text
m + ceil(m / D) + ceil(r / R) + 1
    <= m + r + ceil(m / D) + 1
    <= L + ceil(L / D) + 1 = B
```

该上界不要求 `R` 与 `D` 之间存在任何顺序关系。混合记录集合的描述符/revoke 控制块数量可能多于全元数据情况下的描述符数量，但把一个元数据信用换成一条 revoke 至少省下一个完整元数据数据块，足以支付至多一个 revoke 日志块；末尾的 `+1` 是提交记录。因此预算覆盖任何合法混合，无需再加一份额外的 revoke 份额。小环形会通过 `C - 1` 上限削减下一次追加的可选预算，但不会削减当前追加所需的空间；截断之后，并不保证下一次追加不再需要回收。`usable_log_capacity()` 统一定义「环形容量减去一个保留空块」；追加准入、单个超大事务检查以及检查点目标上限都使用该值，确保完整排空之后目标始终可达。

这是在空间耗尽之后的回收批次目标，而不是 handle 准入阶段的日志空间预留协议。`begin` / `reserve_more` 目前只检查事务信用，未触发 `JournalBusy` 的追加不会为下一次追加建立预留；在元数据已经被修改之后，提交仍可能触发同步检查点。若要把空间保证引入事务准入，就需要同时覆盖 handle 扩展、running/committing 配额与释放生命周期，这与本策略相互独立。

压力选择只读取被选中的前缀、后缀的第一项与尾部凭证（tail credential），而不先复制整个队列。被选中的事务按顺序写回冻结元数据（同一块的较新版本最后写入），执行一次 home-block flush，然后更新并 flush 日志尾部一次。只有在这两个持久化屏障与适用的恢复状态处理都成功之后，事务及其日志空间才被逐一释放；若写回、flush 或尾部更新失败，则所有待处理工作（无论是否被选中）都保留，日志被中止（abort）。当保留后缀时，先按退役事务涉及的块键，定向回收没有 pin、没有新所有者的干净元数据缓存条目。检查点只负责释放退役事务的占用并做定向回收，不使用批次计数来驱动通用缓存清理。显式的 `sync_filesystem` 在排空与最终 flush 之后保留全缓存回收，而检查点 worker 本身只定向处理退役事务，不会仅因整个 FIFO 被选中就扫描无关缓存。持久化恢复标志所需的缓存失效继续遵循既有的一致性协议。

普通缓存的需求由 `MetadataBlockCache` 自行计算：当常驻块 payload 超过 4 MiB 软保留配额时，回收就需要推进；不维护任何检查点批次或预算镜像。该缓存还有一个 `has_reclaim_demand: AtomicBool` 提示，使没有回收需求的挂载访问可以跳过缓存 mutex。每次索引插入、移除与失效都在已经进入缓存 mutex 的情况下，按实际长度更新该提示；普通缓存命中或挂载访问不递增任何计数器。该提示只使用 Relaxed 读写，不发布缓冲区内容，也不取代索引或驱逐资格（eviction eligibility）的锁保护；在并发变更之前观测到的提示，可能会推迟当前维护或触发一次冗余的加锁复检，但不影响缓存一致性。`Ext4Mount` 是 KVFS 超级块唯一的挂载私有对象，内部仍用 `RwLock<Ext4SbInfo>` 保护核心；当读或写访问 guard 结束时，在挂载保护释放之前，它会向缓存提供至多检查 64 个条目的扫描预算。只读挂载访问也提供同一入口点，无需先发生日志压力或 syncfs。

缓存 mutex 统一保护索引、需求复检、游标与驱逐资格；预算按被检查的条目计费，脏、pin、后续所有权（later ownership）与冻结镜像都会被保留。游标固定每一轮的结束块键，使持续新增的高地址不会延迟回绕。每个索引条目还携带一个 `was_referenced` 位，由同一 mutex 保护：首次插入不计为复用，之后的命中的在既有索引临界区内设置该位，不增加锁或原子读-改-写。当增量扫描遇到置位的条目时，它清除该位、为本轮保留该条目并继续推进游标，同时仍计入 64 条目检查预算；只有之后未被命中的条目才按原有资格规则被驱逐。这是一种单比特二次机会（second-chance）策略；它不维护精确的 LRU 链表，也不会在单次调用内回绕重扫以凑够驱逐数量。热集混合冷访问以及循环访问超出容量时的请求计数，参见 [Metadata Cache Reclaim Validation](metadata-cache-reclaim-validation.md)。检查点定向回收与显式全量回收不受访问位延迟，仍会检查 pin/所有权/冻结镜像。一次访问只执行有界扫描，绝不执行周期性全量扫描；剩余需求由后续挂载访问推进。普通读取/插入不会自行驱逐。分配器变更仍持有挂载写 guard，维护入口点在其分配器锁与预取/权威重读窗口结束之后运行；预取集合本身已经钉住其槽位，不依赖外层排他来承受普通回收。读 guard 下的维护仍通过既有入口点运行。回收不执行设备 I/O，因此分配器临界区内不会放入新的冷读插入。显式全量回收与失效会重置扫描游标。

这样就在「刚好够本次追加」的频繁屏障与「排空一切」的长同步等待之间，为下一次事务保留了空间预算，而不引入固定比例水位（watermark）、后台 worker 或年龄触发。大事务或极小的环形仍可能需要排空。文件与超级块同步在日志 I/O 之前释放挂载状态。活跃元数据操作内部的信用重启仍可能持有变更 guard。吞吐与尾延迟是否改善，必须分别针对最短前缀基线与全量排空基线重新测量；预算本身并不构成性能收益的证明。

只有当批次排空 FIFO 时，才按批次中最后一个事务的策略处理恢复状态；当保留后缀时，使用 `next_oldest` 把日志尾推进到第一个剩余事务，使日志保持活动且保留 ext4 恢复证据，同时不执行缓存失效或可变元数据重载。`PreserveDuringRecovery` 事务被追加之后，会在日志持久化执行锁下立即同步执行检查点，因此如果它出现在批次中，它必须是最后一个，且排空之前不会有更晚的普通事务加入。批次可以包含更早的 `ClearAfterCheckpoint` 事务，这种情况下整个批次仍保留恢复证据并重载最新的可变元数据状态。所有策略记录都会在冻结镜像写回之前校验其存在。尾部校验借用批次中已有的持久化证据迭代器（persisted-evidence iterator），不构造第二个凭证容器；日志超级块只有在所有连续性检查完成之后才写入。此处冻结镜像仍逐事务写回，跨事务合并元数据块写回尚未实现。

普通 inode 的同步目标保存在由 VFS inode 组合持有的 `Ext4InodeState` 中，日志中不建立全局 inode 编号表。普通 inode 表暂存与零链接暂存（zero-link staging）在发布元数据时，还会保存 handle 所属 `RuntimeTransaction` 的 `Arc`。已提交状态由该对象的 Checkpoint/Finished 阶段判定，而不需要把长期保留的 32 位 tid 与当前序列号比较；长时间的 inode 常驻、检查点退役与序列号回绕都不可能使一个旧目标再次指向新事务。每个 inode 分别保留 full-sync 与 datasync 目标。仅时间戳的 inode 表更新会推进 full-sync 目标。extent 变更（包括外部叶编辑）把其 handle 记录为两种意图（intent）的目标。新加载的普通 inode 保守地继承加载时观测到的最新 running 或 committing 事务。无归属的发布（unattributed publication）会使目标证据失效。非普通 inode 继续选择最新事务。

文件同步在采样目标之前，先等待其有限的 PageCache 数据范围。新追加的提交通过其设备 flush 覆盖采样之前完成的数据。当 inode 有更新的已完成数据代（data generation）时，已提交的目标仍需要一次设备 flush。成功的屏障只确认其采样的那一代。计数器饱和时，后续每次同步都保留其屏障。

legacy orphan 链指针的更新分为两类：当前操作的常驻 inode 在其 inode 表更新成功之后，注册该 handle 的事务，但不覆盖常驻时间戳，也不确认尚未暂存的脏时间戳。移除一个非头节点时，前驱只有一个 inode 编号；拼接其 `dtime` 链指针是移除事务的内部恢复记账，不改变前驱的文件属性或映射，因此不推进前驱的 fsync 目标，也不创建临时 inode 来模拟常驻对象。拼接、被移除 inode 的链更新以及适用的释放操作在同一事务中提交；当事务尚未提交时，恢复仍会看到旧链以及该事务尚未释放的 inode。该例外不适用于前驱自身的属性或 extent 修改。任何目标判断之前都会检查日志是否已中止；commit/flush 错误沿用既有的 abort 与 VFS 错误观测路径。

`Ext4Storage` 与文件及超级块同步执行器共享已挂载设备、日志、元数据槽位与分配器。普通元数据写者在挂载写 guard 之前取得变更准入。范围选择、稳定数据提交以及不需要预留或预分配清理的映射完成，可以在检查点期间进行。准入覆盖从信用预检、handle stop、事务冻结到任意检查点前缀的选择。在可 revoke 事务的常规 fsync 期间，追加范围的预留在所有日志镜像冻结之后才释放变更准入。日志持久化锁继续串行化磁盘追加与尾部变更。新 handle 准入可以在已初始化的日志上进行。持久化的文件目标可以在不取任一挂载 guard 的情况下发出其数据屏障。两个同步执行器在返回之前都会把日志中止发布到 VFS 超级块。`syncfs` 与 KVFS 卸载写回仍会提交运行中事务并排空所有检查点。发布元数据的写回批次会将其运行中事务标记为需要有序数据屏障。多个批次与 inode 可以共享该依赖。一旦所有 handle 停止，冻结事务会在写入恢复证据或日志之前先 flush 其数据。新 handle 把依赖注册到下一个事务。纯元数据提交跳过数据屏障。`i_disksize` 范围内的稳定覆写使用 inode 的数据代及其 fsync 或 syncfs 屏障。

PageCache 仍会把 folio 聚合到固定上限；脏范围所需的数据块已由 `write_begin` 或 `page_mkwrite` 纳入延迟分配记账，写回不再扫描整个范围来生成静态的空间/信用计划。实际写回按字节游标推进，并对每个已处理的已映射、未写入或空洞分配 run 再次调用 `map_blocks()`；未写入转换与空洞分配/插入/转换按实际发生的 run 增加信用使用量，并优先通过 `JournalHandle::reserve_more()` 扩展当前事务。事务信用上限只由 journal 引擎在 `begin()`/`reserve_more()` 内部拥有并强制执行；文件层既不读取也不重新解释它。如果 handle 无法扩展，核心先 flush 当前数据、只推进该前缀的 `i_disksize`、清除本事务已经满足的数据依赖、同步提交事务并精确释放该前缀的 delalloc 预留，然后从同一游标开启下一个事务。可选预分配只使用扣除保留块与所有 delalloc 预留之后剩下的块，游标预算按写回实际注册为内存预分配空间的块数递减；脏窗口本身照常分配并标记在位图中，注册不会改变该分配的大小。只有最后一个事务发布完整大小。写与共享映射缺页入口点会更新时间戳；完成时保留 inode 当前的时间戳，包括并发的 setattr 变更。分配/未写入完成共享有序引擎；后台写回调度属于后续阶段。

操作保存点（savepoint）、操作 token 与操作局部的元数据字节副本已被移除。一次 ext4 变更在首次元数据访问之前，就完成对格式、目标状态、空间、信用与 extent 路径可表达性的检查；分配器在位图/描述符/超级块字节与空闲 extent 缓存的私有副本上完成计算，然后才发布。JBD2 handle 维护信用与元数据/revoke 成员关系，并在事务中记录有序数据依赖；显式 stop 会归还未使用的信用并返回记账错误；journal 自身维护 abort 状态。多个 handle 可以独立停止。只有元数据/revoke 访问才会把当前 handle 标记为已发布更新，即使对应的块已由同一运行中事务的更早 handle 加入；事务成员关系一旦发布，就不能由单个 handle 沿其路径在本地移除，因为其他 handle 可能已经共享同一元数据块；之后的元数据访问失败会中止日志。数据 I/O 的持久化依赖与此标记无关：元数据访问之前的普通错误会保留数据依赖、允许脏数据重试，并且不会仅因数据写成功就中止日志。设备/校验和/状态机错误，以及任何在元数据已发布之后发生的普通错误，同样会永久中止；提交或检查点 I/O 失败也会在返回错误之前记录 abort，后续同步与变更不得把残留的 `committing`/检查点状态当作成功。已经发布到内存的字节、缓冲区所有权以及已成功的其他操作所做的修改，不会跨系统调用回滚。尚未发布的私有副本，或刚获取但尚未发布的 ext4 资源，仍由具体算法显式清理。这与 Linux JBD2 一致：handle 负责信用与缓冲区成员关系，失败通过日志中止传播，而不是另建一套系统调用事务系统；崩溃后的一致性由磁盘恢复证据与重放保证。

如果 Linux 创建的干净 v2 日志尚未声明 revoke 特性，首次变更会先持久化启用该特性，然后才允许事务/检查点重叠；v1 日志没有特性位图，继续在每次提交之后回退到同步检查点。这样，元数据块的释放/复用仍满足下文所述的 revoke/复用约束。普通变更不再无条件强制提交；成功关闭 handle 之后，其修改留在运行中事务里，由信用、日志空间与显式文件系统同步在同步阶段决定提交时机。truncate 的 orphan + `i_disksize` 更新仍被强制提交，保证在释放旧块映射之前存在持久恢复点；恢复期 orphan 清理仍同步完成提交/检查点。基于时间的触发与后台 worker 留待同步驱动的状态机稳定之后再处理。

缺少 JBD2 revoke 特性且无法升级的日志，仍以同步排空（synchronous drain）作为其安全前提：在释放 extent/xattr 元数据块时，核心会把退役块从当前 handle 的元数据集合中遗忘（forget），而不是生成磁盘不支持的 revoke 记录。由于新变更开始之前不存在更旧的未检查点事务，恢复没有需要压制的旧元数据镜像。可升级的 v2 日志则会在任何事务重叠之前 flush revoke 特性，后续释放路径必须写入 revoke 记录。

`ExtentPath` 持有从内联根到目标叶每一级的缓冲区、被选中的条目以及逻辑上下界，并负责叶重写、索引键传播、平衡分裂（balanced split）与空叶剪除（empty-leaf prune）。路径查找把每一级的字节直接移入路径，避免为父级 sidecar 再制作一份元数据块的完整副本。常规 extent 插入与未写入转换必须在单一路径内完成，不再进入整树重写；范围移除仅当整个范围属于同一叶时才局部更新，跨叶的 truncate/remove 会在任何元数据写之前回退到整树重写。局部分裂会平衡旧节点与新节点，避免由 `capacity + 1` 个条目形成「满节点 + 单条目节点」，那会在后续插入时反复分配元数据块。

### 回收事务批处理与物理空间准入

运行时零链接驱逐的 prepare、release batch 与 finish 三个阶段各自仍使用有界 handle，但阶段结束不再无条件强制提交。它们可以与命名空间修改共享运行中事务；显式同步、信用或日志空间压力仍会驱动提交。每个已提交前缀都保留 orphan 与剩余 extent，因此恢复流程仍能完成回收。在准入与 handle 创建成功之后，每个阶段分别禁止将死 inode 进一步做 extra-isize 扩展，以免在 EA 已被清理之后因后续 extent/inode 更新而重新分配 EA 块，并且不依赖上一阶段遗留的运行时标志。prepare 准入失败不会改变该标志。只有最后一个 VFS 引用释放时才进入运行时驱逐，而这些失败路径不得被当作对仍有打开 fd 的 inode 执行的普通 inode 操作。恢复强制提交/检查点的边界，以及普通 truncate 先提交 orphan/收缩后的磁盘大小的边界，均保持不变。

`AllocatorState::pending_frees` 保存等待复用的物理范围及其块计数，按块组查询，并按事务 ID 解除保护。同一块组、同一事务的相邻范围会合并；每事务反向索引使完成通知只访问该事务涉及的块组。分配只查询分配器状态，不再通过 journal/事务锁复制全局物理范围。JBD2 只管理事务生命周期；在持久化成功且事务进入检查点之后，文件系统 journal 粘合层（journal glue）先释放日志锁，再通知分配器。停止 handle、freeze、缓存回收/重建与提交失败都不得解除保护，也无需等待 home 检查点。已提交日志与 revoke 协议保证恢复顺序。

连续物理范围由分配器按块组释放，每段至多 256 块：在验证位图之后，它更新本地位图、空闲 extent 缓存、块组计数与超级块计数，为每段登记一条待复用记录，并发布元数据。元数据数据块仍逐块被遗忘/revoke；`JournalHandle` 不持有物理释放范围或释放算法缓存。跨段失败必须通过变更错误中止（mutation-error abort）处理，部分已发布的释放不得被当作普通准入失败。当存在待复用块时，盈余注册（surplus registration）在分配器锁下被暂停，以免承诺出去那些位图空闲但尚不可复用的块。

每个运行时驱逐批次只读取最右侧叶及其路径，并至多裁剪调用方给定的数据块数。若某叶被保留，则就地重写，并沿路径回收空叶与空父节点；它不收集整个文件的 extent、重建剩余子树或分配新的树块。该计划包含叶内容与执行所用的配额；批次先用日志的单 handle 容量检查来校验，若超过上限则减半并重新规划，只有当最小批次仍超过上限时才返回 `NoSpace`。该检查与 begin/准入共享，且不得通过捕获通用 `NoSpace` 来重试，否则会把物理空间问题与提交失败混淆。若批次能放入空事务，但当前事务剩余配额不足，则既有信用准入会提交该事务。执行前会使 inode extent 状态缓存失效，阶段前缀继续满足 orphan 恢复契约。

`metadata_journal_for_allocation` 在没有活跃 handle 的情况下、于挂载变更排他下执行准入。物理需求与日志信用相互独立：命名空间使用既有目录容量检查返回的块数，加上受影响 inode 可能新建的 EA 块；xattr 使用已经校验过的存储计划。当存在待复用块时，写回只估算下一个叶范围内的映射操作：mapped 不需要数据块或树块；unwritten 复用状态转换的边界处理，并根据转换后的叶条目数与实际分裂布局计算额外树块；hole 统计数据需求与一个连续分配结果的插入布局。物理相邻在分配之前未知，因此对 hole 取「不并入旧 extent 的插入结果」作为上界；当叶有容量时，树块需求为零。分裂计数与执行共享路径容量、分区与根增长检查。

当存在待复用块时，当前写回的可选预分配会被暂停，以免为可选增长而提交无关的释放。每次映射操作完成之后，handle 会被停止并重新执行准入，继续共享同一事务；只有信用或实际空间压力才触发提交。写回游标只保留当前未确认前缀所属的事务 ID；完成状态仍从日志既有的有序检查点队列与检查点完成位置查询，不另外维护持久化状态的镜像。每次准入与 handle 完成（包括错误返回）之后，都统一确认已提交前缀、释放对应的 delalloc 预留并推进已结算偏移；显式 Restart 也走同一路径。之后的 abort 不会撤销已经成功的提交。普通的 handle stop 或提交失败不确认前缀；之后的错误只报告已经确认的已完成字节数。完整的未写入转换与容量足够的局部转换无需新的物理块。EA 扩展需求单独计算。先完成信用准入，再用 `free_blocks - preallocated_blocks - pending_free_blocks` 判断空间；若不足，先回收推测性空间并重新检查，若仍不足才提交一个空闲的释放事务。该检查不是通用空间预留，也不保证连续物理范围；分配器原有的搜索与错误契约仍然有效。没有物理增长上界的 legacy 变更仍保守提交；普通 truncate 的整树回退被保留，而运行时驱逐不再使用它。整个操作不得在已经部分修改元数据的 handle 内部重试。

同步屏障、精确的 inode 同步 tid、恢复标志生命周期与后台 worker 不在本次变更范围内。测试覆盖缓存重建之后的复用隔离、提交失败、空间充足/最后一块时的准入、预分配绕过保护、跨回收阶段的事务共享，以及在阶段提交前后丢失运行时状态后的恢复。阶段镜像测试并不等同于撕裂写（torn-write）或设备易失缓存重排序测试。

### 命名空间零链接删除

```text
namespace transaction
Delete dirent
  -> decrement nlink
  -> when nlink == 0, add to an orphan-file slot first; if full, fall back to the legacy orphan list, and persist zero-link metadata
  -> return the updated parent/target inode to the kext4 KVFS layer

The last VFS inode/open-file reference is gone
  -> KVFS SuperBlockOperations::evict_inode
  -> Drop the PageCache and delalloc reservation
  -> If an external xattr block exists, release it first
  -> truncate extent-backed data blocks
  -> Remove orphan entry
  -> Free the inode bitmap entry
```

命名空间事务不释放 inode 编号、xattr 或数据块。既有 VFS/打开文件引用继续持有同一个 `VfsInode` 及其组合的 ext4 私有状态，因此它在零链接之后仍可读写；新的命名空间 `iget()` 会拒绝零链接 inode，不会把 orphan 重新实例化为可达文件。对应的命名空间信用只覆盖 dirent、nlink 与 orphan 元数据；后续最终驱逐的 extent、外部 xattr 与 inode 位图工作不得提前计入 rename/unlink/rmdir 预留。旧的单事务恢复/测试驱逐路径按当前 extent 树的实际元数据目标估算，而运行时 kext4 KVFS 层继续使用有界的三阶段驱逐。

### 写回推测性预分配空间

```text
surplus sampled by writeback        -> Registered (inode logical map + group twin table, published inside one allocator critical section)
later write hits a registered span  -> Consumed (whole/prefix/suffix/interior consumption, the remainder split into new Registered entries)
shrink truncate                     -> Clipped (the part past EOF reclaimed, the prefix stays Registered)
last writable close                 -> Dropped (only when no delalloc reservation remains)
writeback settlement (reserved==0)  -> Dropped (only when no writable open remains; a racing settlement may defer to the next one or eviction)
eviction                            -> Dropped (unconditional, including cache eviction with nonzero nlink)
```

一个 space 是一个承诺——「给定文件的给定逻辑范围将由这段物理 run 满足」，它只存在于内存中：位图、块组描述符与 inode 都不记录它，且在它被消费之前，块不会进入 `i_disksize`、也不会写入磁盘，因此崩溃或卸载在磁盘上留下零残留。它同时注册在两个视图中，并且两侧只在同一个分配器临界区内一起变化：只在单侧有效的条目不保护任何块，也不承载任何可兑现的承诺。inode 侧按逻辑起始块索引，用于消费查找；块组侧按 `(group, start physical block)` 索引，用于块组扫描排除与 ENOSPC 丢弃；每个孪生条目（twin entry）都持有其所有者的强引用。

守恒不变量：`preallocated_blocks` 始终等于块组侧孪生段长度之和；每次变更之后都由 `debug_assert_prealloc_conservation!` 检查。块组侧的强所有者引用使 space 不可能先于 inode 对象被释放，因此驱逐必须无条件丢弃；否则孪生表会留下悬空条目。

空闲记账不受 space 影响：`free_blocks_count()` 返回磁盘聚合值，未消费的盈余仍计为空闲（与 Linux statfs 相同的记账），因此「聚合值非零但选不出块」是正常状态，由 ENOSPC 重试阀处理，而不是从空闲中扣除盈余。

与 Linux 的差异：这里没有 `MB_GROUP_PA`（inode PA 未命中时使用的局部性块组回退）的对应实现。kext4 没有局部性块组 PA 生产者；写路径上的长度归一化（length normalization）不会放大小于 `EXT4_PREALLOC_MIN_WRITE_BLOCKS`（4 块）的请求，因此小写不会产生盈余，也就不会注册 space。

写回 Hole 分支把诞生（birth）与消费（consume）接入生产路径：先消费已注册的 space（命中时按 1:1 规则取得物理跨度，在分配器临界区内标记位图并重新拆分剩余的头部与尾部）；只有未命中时，分支才对长度做归一化并分配，分配成功则在同一锁区段内注册盈余。**因此，消费是 space 到达磁盘或位图的唯一时点**（Linux `ext4_mb_mark_diskspace_used` 只标记被消费的跨度），而诞生只写内存索引；块位图、块组描述符、空闲 extent 缓存与空闲聚合在 space 被消费之前都对其一无所知。

`MAX_PREALLOC_SPACES_PER_INODE`（16）是诞生准入阈值，而不是存活条目上限：一旦 inode 的映射已持有 16 个条目，新条目就会被拒绝，从而阻止在稀疏区域之间跳转的长生命周期写者无限制地注册未消费的空闲 run。消费一个内部跨度会把一个条目替换为一个头部与一个尾部，因此映射可以超过该阈值，这些条目会一直存活到之后的消费或丢弃；该阈值与共享同一块组的其他 inode 也无关。相邻的诞生会融合，因此追加型写者通常只保留一个。达到阈值只是普通的「本次不预分配」，不是错误。

## 算法流程

namei 变更先校验父级/名称，查找目标 dirent，检查 inode kind 与磁盘格式约束，然后在单个日志事务中完成 dirent 与 inode 更新。Rename 按 prepare、replace、delete、finalize 的顺序进行，从而保持目录父链接计数与 `..` 更新一致。

目录插入的信用按该操作的上界预留；槽位查找、追加、HTree 转换与分裂由执行路径决定。`DirectoryInsertPlan`、路径枚举及其派生字段已被移除；信用计算不读取目录内容，也不依赖空间预检选择了哪条路径。`Ext4Credits` 组合 inode、dirent、HTree 与 extent 各自的预算。extent 层根据已为 inode 校验过的当前树深度，计算一次追加的新块数与旧路径重写的上界。一次插入复用旧的外部块，并在每一级至多增加一个兄弟节点；内联叶溢出（inline leaf spill-out）与根高度增长也计入上界。只有已启用索引但尚未建立索引的单块目录才会被转换，且只有这时才计入两次追加；第二次追加按至多再增长一级高度做预算。目录是否使用 HTree 由文件系统特性与 inode 索引标志共同决定，查找、扫描、修改与信用计算共享这一判定。分配器层导出的 `BLOCK_ALLOCATION_METADATA_CREDITS` 统一表示分配元数据加上新块的创建访问；父目录增长与 mkdir/长符号链接的子块都复用这一定义。

空间检查仍在发布元数据之前校验目录与 extent 容量，并且只返回所需块数。它保留了「没有空闲块时就地插入仍能完成」的行为，并防止当前没有本地回滚的命名空间路径在分配失败后留下半完成的修改；它不再参与日志预算协议。转换之后立即分裂时，仍把 extent 空间作为两个独立的单块映射来检查，不能假设物理分配连续。传统块指针目录仍可使用既有槽位；其映射增长会在准入之前被容量检查拒绝，因此块指针绝不会为了预算而被误解码为 extent 根。

该预算是保守上界；就地插入也会申请相同的操作信用，handle stop 会归还未消费的部分。单个请求若超过日志事务容量，则返回 `NoSpace` 但不中止；当多个 handle 的信用总和恰好等于上限时允许加入，超过上限时先关闭对旧事务的准入，然后提交入口等待既有 handle 退出。文件系统变更在挂载写锁下串行执行，准入使用既有活跃 handle 计数来拒绝嵌套，然后持久化旧事务，因此调用方在持有挂载锁时绝不等待自己的 handle。该等待复用事务状态队列；stop、commit、checkpoint 与 abort 都通知该队列，且不新增独立的预留状态。

若在发布元数据之前信用不足，则原样返回 `InsufficientJournalCredits`，对 VFS 映射为 `ENOSPC`，且不中止日志。若在元数据已发布之后信用耗尽，说明漏掉了修改前校验；按事务不变量，该失败升级为 `InvalidJournalTransaction` 并中止日志，当前调用向 VFS 返回 `EIO`；后续变更在日志入口返回 `JournalAborted`，映射为 `EROFS`，并且不会先去修改日志特性或超级块元数据。日志中止状态是禁用写入的依据。`Ext4MountWriteGuard` 借用调用方已有的超级块，并在释放挂载写锁之前，把中止发布到其既有的 `RDONLY` 标志，阻止后续缓冲写进入页缓存；重新挂载为可写时同样校验日志中止状态，失败时既不应用挂载选项也不清除只读标志。缓存写校验与 delalloc 预留也检查同一中止状态，使 VFS 标志的更新窗口不允许页继续被置脏；不存储额外的超级块引用或只读字段。

`JournalTransactions::ensure_writable()` 与 `is_aborted()` 读取日志的 `has_abort_error` 投影，避免健康的缓冲写反复进行共享事务 mutex 访问。首个错误保留在 `inner.aborted` 中。Abort 在 mutex 下存储该错误、以 Release 发布标志，然后解锁并唤醒等待者。Acquire 观测者不会通过该标志访问事务数据。准入、信用与阶段变更保留其加锁的中止检查。只有一次成功的空状态重放重置才会在同一 mutex 下清除错误与投影；重置失败则二者均保持不变。并发的准入检查可能先于 abort 发布，且不会为整个写授予可写性。

`ut-tests/namei/` 中的预算回归覆盖就地插入、带有碎片化内联/外部 extent 的 link/rename、HTree 转换、转换后立即分裂，以及带外部 extent 的既有 HTree 叶分裂。这些特殊路径在各自信用上限内完成，并在重新打开后检查持久性；少一个准入信用时返回 `NoSpace`，不向磁盘写入任何内容，链接计数不变，且没有 abort。`ut-tests/jbd2/transaction/` 验证精确容量、真实等待与 stop/abort 唤醒；`ut-tests/journal/` 与 `ut-tests/vfs/` 验证嵌套准入、信用耗尽时的中止边界、重挂载校验以及缓存写的 errno。一个固定的 64 信用事务覆盖跨越 HTree 转换的连续硬链接，断言它们仍共享同一运行中事务，并在重新打开后检查持久性。

磁盘目录语义由既有对象分层承载：`RawDirectoryEntry` 在一个地方处理 `rec_len` 的编码与解码，并与 Linux `ext4_rec_len_from_disk()` 一致，把原始值 `0` 与 `0xffff` 解释为整个目录块；64 KiB 的整块写回使用 `0xffff`。`HTreeRootInfo` 在一个地方校验根固定字段与磁盘哈希版本，随后 `Ext4SbInfo::decode_htree_root()` 结合 `large_dir` 校验树深度并解码 count/limit，因此读写路径不再各自维护一套根规则。磁盘根只接受 Linux 的 `0/1/2/6`。磁盘 `Ext4DiskSuperblock` 只存储 `s_def_hash_version`、`s_hash_seed` 与 `s_flags` 这些事实；`Ext4SbInfo` 在挂载时按 `ext4_hash_info_init()` 校验默认版本，并且只在启用 `DIR_INDEX` 时解释有符号性标志。显式 unsigned 优先，显式 signed 保持 signed；两者都未设置时，按当前 Linux 全局 unsigned-char 语义生成运行时 `hash_unsigned=3`。该初始化阶段只建立挂载状态；可写 VFS 挂载会在 root inode 建立之后、超级块发布之前的 finalize 边界把 `EXT2_FLAGS_UNSIGNED_HASH` 写回，而只读挂载不修改磁盘。这对应 Linux 生命周期：`ext4_hash_info_init()` 先解析策略，`ext4_setup_super()` 再提交超级块。HTree 入口点在运行算法之前，把磁盘根版本与该运行时偏移结合起来，因此调用方无法从裸参数重新拼出策略。因此 SIPHASH 是合法的根格式，但由于 KExt4 目前还没有 fscrypt 名称密钥，它会在首次哈希计算之前返回 `Unsupported`，而不会被误报为目录损坏；依赖该哈希的命名空间事务因此无法选择或写入相应的 HTree 叶，并以失败告终且不提交元数据变更。Orlov 顶层目录放置走一个单独的入口点：Linux `find_group_orlov()` 为该入口点重建 `dx_hash_info`，固定使用 signed `DX_HASH_HALF_MD4` 与 `s_hash_seed`，不读取 `s_def_hash_version` 或 `s_hash_unsigned`。KExt4 保持同一边界，因此默认版本为 LEGACY、TEA 或 HALF_MD4 的镜像都会得到相同的 Orlov 起始 flex；这可能改变旧版 KExt4 的目录放置，但它恢复了 Linux 分配器语义，且不改变磁盘 HTree 格式。

kext4 的 KVFS 层 create、mkdir、mknod 与 symlink 回调收到同一操作的 `&Cred`，先用 `inode_init_owner()` 依据父 inode、`fsuid/fsgid` 与 setgid 继承规则推导 mode/UID/GID，然后把显式的 `uid` 与 `gid` 参数传入 KExt4 namei 事务。核心 inode 构造器不读取当前任务，也不提供固定 root 所有者的运行时默认值；测试镜像构造必须显式传入其夹具所有者。

一次 xattr 修改会一次性解码内联 xattr 与外部 xattr，并在同一变更计划内完成存在性检查、值更新、存储布局选择与日志信用计算。普通 set/remove 始终使用 inode 当前的 `i_extra_isize`，不借 xattr 系统调用的机会扩大额外字段：set 先尝试把发生变化的条目放入 inode 主体，若放不下，则只把该条目放入单个外部块；无关条目留在原区域，remove 同样只删除目标条目。提交时，它一并维护 `i_file_acl`、`i_blocks`、与 Linux 兼容的外部条目哈希、块哈希、块校验和与引用计数。内联条目的 `e_hash` 按 ext4 格式保持为零；而对每个外部条目，基于名称与按四字节填充的值计算 rotate-xor 哈希，随后块头按条目顺序聚合 `h_hash`。`Ext4XattrSetMode` 表达 no flag、create、replace 与 create+replace 四种组合；组合标志在属性存在时返回 `EEXIST`、缺失时返回 `ENODATA`，且不是通过在锁外预查询实现的。当允许替换时，若既有值逐字节相同，核心会在布局规划、日志 handle、元数据写与 ctime 更新之前返回。有效 want 遵循 Linux 超级块初始化策略：当 inode 大于 128 字节时，先为 Linux 已知的扩展 inode 字段预留 32 字节；只有当文件系统声明 `RO_COMPAT_EXTRA_ISIZE` 时，才把它与磁盘上的 min/want 取最大值。新 inode 会在分配事务中把这个有效 want 直接写入 `i_extra_isize`，因此首次普通写回无需仅为填充新 inode 而读取并规划 xattr。当既有外部属性集合逐字节未变时，直接复用原块，即使它是共享块且分配器已满，也不触发 COW；只有当外部内容变化时，才要求既有私有块可就地重写，或分配器仍有空闲块；因此，在满盘上更新但其目标条目仍可在当前布局内完成时，不会被误报为 `ENOSPC`。`Ext4Inode` 从磁盘 `i_flags` 暴露 immutable 与 append-only 状态；kext4 KVFS 层在 iget 时把它们映射为 KVFS `NodeFlags`，使通用 xattr 权限层在进入命名空间或 KExt4 变更之前返回 `EPERM`。

除 xattr 自身的更新与零链接驱逐外，每个普通 inode 置脏入口点都先尝试把既有 inode 的 `i_extra_isize` 增长到超级块运行时有效的 `want_extra_isize`；这覆盖普通文件写/截断、extent 更新、chmod/chown/utimes 以及目录 namei 元数据，而不仅是文件写。Xattr apply 走底层 inode 表辅助函数，使扩展过程不会递归进入 xattr 变更。当目标布局无法容纳所有 xattr 时，回退到磁盘上的 `min_extra_isize`；若仍容纳不下，则保持当前大小并继续普通元数据更新。当内联区域需要收缩时，规划器按 Linux 的逐条目策略反复重扫：它先迁移足以一次性释放所需空间的最小条目，否则迁移本次扫描中所见最后一个外部块能够容纳的条目，然后继续；`system.data` 不允许被移出。迁移、inode 主体重编码与 `i_extra_isize` 更新属于同一日志事务；handle 只为新增的外部元数据目标扩展信用，事务引擎使用挂载时固定的日志上限拒绝越界扩展。当需要新的外部块时，块分配在进入 layout apply 之前完成；若规划之后的空闲空间竞争返回 `NoSpace`，则记录 `no_expand` 并继续普通 inode 元数据更新。设备 I/O、校验和或元数据损坏仍作为日志完整性错误向上传播，绝不能被当作可选的扩展失败而静默忽略。一旦确认不存在可行的扩展布局，`Ext4Inode` 会在其常驻私有状态中记录一个等价于 Linux `EXT4_STATE_NO_EXPAND` 的标志，使后续写不再反复读取、校验并规划同一批 xattr；成功删除一个 xattr 会清除该标志，因为 inode 主体/外部空间已发生变化。`JournalBusy` 或暂时性日志信用不足发生在任何实际布局迁移之前，不会被记录为永久失败，后续事务仍可重试。

`list_xattrs()` 使用 `Ext4XattrNameSink` 每次借用每一个已校验的磁盘名称，只校验值的范围而不复制值。kext4 KVFS 层在 sink 中补上 `user.*`、`trusted.*` 与 `security.*` 前缀，并继续把结果流式传出，不构造 `Ext4Xattr`，也不构造完整名称的中间 vector。变更成功之后，kext4 KVFS 层会把核心 inode 的 ctime 同步回共享的 VFS 标识。零链接驱逐复用外部 xattr 块的清理逻辑，先释放 EA 块，再释放 inode 位图条目。

Truncate 使用 orphan 文件（满时回退到 legacy orphan 链表）来保护普通文件收缩。KExt4 的 `InodeOperations::set_len()` 顺序为 `prepare_regular_inode_truncate()` → `VfsInode::truncate_setsize()`（先发布 VFS i_size，再 unmap/缓存截断/unmap）→ delalloc extent 状态尾部移除 → `finish_regular_inode_shrink()`。是否删除 delalloc 由旧的 `i_size` 决定，是否释放磁盘映射由旧的 `i_disksize` 决定；因此截断到 `[i_disksize, old i_size)` 或恰好截断到 `i_disksize`，在脏 folio 被丢弃之后仍会同步减少 `i_reserved_data_blocks` 与挂载聚合量。这与 Linux ext4 `setattr` 路径的职责分层相符：它在 `i_size_write()` 之后运行内部 `truncate_pagecache()`，再执行文件系统块截断。即使 `prepare_regular_inode_truncate()` 已经提交收缩后的 `i_disksize`，它也必须保留旧的 `i_size`，以便随后的 PageCache 能按真实旧 EOF 丢弃 folio、清零同一页的尾部并使映射失效；不新增第二个 truncate 操作钩子。当日志需要重放时，显式恢复先重放并保留恢复标志，然后初始化挂载生命周期内的 orphan 信息，并遍历 legacy 链表与 orphan 文件；即使日志已经干净，只要超级块仍有 orphan 头、orphan 文件条目或 `ORPHAN_PRESENT`，也会执行同样的清理。`nlink > 0` 的普通 inode 会完成被打断的 truncate，`nlink == 0` 的 inode 则复用最终驱逐事务来释放外部 xattr、extent 与 inode 位图。`recover()` 返回 `None` 只表示没有日志重放报告；它不表示未执行 orphan 清理，也不降低成功返回的持久性保证。orphan 文件的后端 inode 通过一个等价于 Linux `EXT4_IGET_SPECIAL` 的内部入口加载，不进入公共 iget、inode 分配器或释放路径。`Ext4SbInfo::orphan_info` 只保留块标识、校验和种子与增量空闲条目计数，层级与 Linux `ext4_orphan_info` 相同；常驻 `Ext4Inode` 保留等价于 `i_orphan`/`i_orphan_idx` 的 `OrphanLocation`，不把运行时索引塞进按需解码的磁盘 inode 值中。`OrphanInfo::add/remove` 直接拥有槽位选择、日志化块更新与空闲条目计数维护；`Ext4SbInfo` 负责 orphan 格式分派、legacy 回退与恢复调度。格式参数借用既有磁盘超级块，I/O 借用既有元数据对象，不新增操作上下文或重复的几何字段。挂载级独占访问串行化槽位修改，因此不需要 Linux 并发分配器的 CPU 哈希、CAS 与原子计数器。该信息只在日志重放之后初始化一次；恢复按块取一次条目快照，每 inode 的检查点重载只重载超级块/块组可变状态并增量维护空闲条目计数，不重扫整个 orphan 文件。

Fallocate 预分配（`Ext4Mount::fallocate_regular_inode_preallocate`，mode 0 与 KEEP_SIZE）遍历 `map_blocks()` 并跳过每个已映射范围（包括 unwritten，因此重复调用是幂等的）。每个 hole 范围开启一个独立日志事务，每批次上限为 `EXT_UNWRITTEN_MAX_LEN`：一个 `Ext4AllocationRequest`（目标取在前一个 extent 之后，ALLOW_PARTIAL）加上一次 unwritten `insert_extent_mapping()`，复用「1 个分配 run + 2 次 extent 变更」的有序写回最坏情况信用模型；`map_blocks()` 已把 hole 长度截断到叶边界，因此插入天然满足单叶约束。批次内的 ENOSPC 立即向上传播，保留已提交批次。失败时，kext4 在返回原始错误之前先结算已提交前缀：把 `i_disksize` 推进到成功分配的末尾（以请求末尾为上限，绝不收缩）并刷新 ctime/mtime，对应 Linux `ext4_alloc_file_blocks` 的 `min(epos, new_size)` 更新及其 `file_modified()` 入口；对 KEEP_SIZE 只刷新时间戳，大小保持不变。已分配的批次作为 EOF 之外的 unwritten 预分配保持已分配状态，可通过 df/fiemap/st_blocks 观测，跨 close 存活，并可通过幂等重试继续。kext4 不像 Linux 那样重试整个循环：其分配器是目标驱动的扫描，重试没有收益。对 !KEEP_SIZE，它先通过 `zero_regular_inode_tail_data()` 清零旧的 EOF 尾部，然后在所有分配都持久化之后，于一个独立的小事务中提交 `i_disksize = end`（即 Linux `ext4_alloc_file_blocks` 的「先 extent 后 size」顺序——崩溃只丢失 size 事务，保留已预分配的块），VFS 层随后发布可见大小（`truncate_setsize`；`VfsFile::fallocate` 在整个分派期间持有数据与失效写锁，在 `i_disksize` 推进之前与发布之后都排除并发写回，因此携带陈旧可见大小快照的写回批次无法到达 UnallocatedWrite guard）。KEEP_SIZE 保持 size/`i_disksize` 不变，只以一个 `Full` 元数据事务刷新 ctime/mtime（Linux `file_modified()`）。delalloc 预留与 unwritten 预分配可以共存：之后的写回命中 Unwritten 分支，就地转换已预分配的块，而不先释放它。支持的 mode 集合通过 kvfs `FileOperations::supported_fallocate_modes()` 能力声明表达：kext4 声明 `KEEP_SIZE`（UNSHARE_RANGE 需要 reflink，与没有共享块的 Linux ext4 一样，直接由掩码拒绝而不是降级为预分配），`VfsFile::fallocate` 拒绝该声明掩码之外的 mode 0、UNSHARE_RANGE、COLLAPSE_RANGE 与 INSERT_RANGE 位（普通分配编码为不置位，与 Linux 相同，总是通过掩码），kext4 入口还额外校验 `offset + len` 溢出与 `max_file_size()`。一个声明了某 mode 却仍返回 `EOPNOTSUPP` 的后端是在拒绝该文件，因此错误会向上传播而不是静默模拟；只有未声明任何 fallocate 能力（空掩码）的后端才由 posix 层模拟。PUNCH_HOLE 与 ZERO_RANGE 由声明它们的后端拥有；kext4 二者都不声明，因此 posix 入口通过清零该范围来模拟它们，这既不释放块也不回收 unwritten 预留（punch hole 把 unwritten extent 转换为已初始化，而不是释放）。这一近似会一直保留，直到 kext4 实现真正的 punch-hole/zero-range，届时它会声明这些 mode 并拥有释放/清零逻辑。

legacy orphan 链的 `i_dtime` 是日志化的 inode 表拓扑，不复制进常驻私有状态。链遍历直接读取元数据缓存中的 inode 表字节，前驱重链接也直接按已校验的 inode 编号就地修改同一批字节；它绝不构造另一个 `Ext4Inode` 来读取或更新前驱。因此两个并发 open-unlink 的 inode 可以任意顺序完成最终驱逐，而不会从旧的私有快照恢复已被移除的 orphan next。

clean-journal 清理的首次事务先建立 ext4 恢复证据；所有恢复清理事务都使用 `PreserveDuringRecovery`，逐一同步完成提交/检查点，并从磁盘超级块/块组描述符重新建立内存状态，防止旧的 orphan 头或分配器计数器被检查点之前的快照带回循环。重建时冻结的 `group_geometry` 地址表保持其挂载时的值：若重放之后某描述符地址与冻结表不同，重载直接返回损坏错误，不会带着分裂的地址状态继续清理。所有 orphan 清理完成之后，恢复会再次确认 JBD2 `s_start` 为零，最后清除并 flush ext4 恢复特性；任一步失败都返回错误，且不先清除最终的磁盘恢复证据。Ext4DiskSuperblock 解码会保留指向 inode 表之外的原始 `s_last_orphan`，给显式恢复一个处理该损坏的机会，而普通挂载仍因非零 orphan 头返回 `NeedsRecovery`。在 `iget` 之前，恢复会一并校验 inode 表上界、保留 inode 范围以及经校验和验证的 inode 位图分配位；编号合法但分配位为零的 orphan 头不会读取 inode 表。inode 成功加载之后，在 truncate/驱逐之前它还会校验：有链接 inode 的 kind 必须是 Linux ext4 可截断的 regular/directory/非 fast-symlink 类型之一，且原始 `i_dtime` 不得超过 inode 上界；legacy next 也必须为零或合法的下一个 orphan 编号。当这些坏 orphan 条件命中时，遵循 Linux `ext4_orphan_cleanup()` 的终止规则，以一个独立的一信用事务把 orphan 头清零。该事务同样使用 `PreserveDuringRecovery` 并计入清理工作，防止重放分支把已经推进的日志序列写回旧状态；只有在清零的提交/检查点完成之后，才可以清除最终的恢复特性。位图读取/校验和、inode 解码、合法但尚未支持的 KExt4 格式或清理错误仍向上返回，该路径不会静默吞掉一般元数据损坏，也不会把未完成的合法清理伪装成成功。

truncate 与预分配丢弃的日志信用按实际 extent 结构计算：inode 根、重建的 extent 树块、需要 revoke 的旧树块，以及被释放范围触及的每个不同块组的一个位图/描述符目标。这里的「unwritten 预分配」指磁盘 extent 树中超出 `i_disksize` 的 unwritten extent（`discard_regular_inode_preallocations()`，对应 Linux `ext3_truncate_failed_write()` 式清理），与上一节写回推测性预分配空间所述的内存 space 无关：后者从不落盘，也不需要信用。数据块数不会一比一地增加日志元数据块，因此不得直接用 `i_blocks` 或已释放数据块数来缩放预留；否则回收大文件一个很小的预分配尾部就会被误判为超出空日志容量。唯一的例外是目录与块映射符号链接的数据块：它们本身就是日志化的元数据缓冲区，因此释放路径每释放一个块就发出一条 revoke，信用为每个实际释放的数据块追加一个 revoke 信用（对应 Linux `get_default_free_blocks_flags()` 对 S_ISDIR/S_ISLNK 的 METADATA|FORGET 语义）；普通文件数据块没有这种开销。结果仍为分配器入口检查保留固定余量，并在任何元数据变更之前计算好。

有序写回插入与 unwritten 转换只使用 `ExtentPath`，因此事务内部不再切换到复杂度取决于整树大小的重建算法。写回执行游标在每一步都读取实时映射；信用为每次实际的 unwritten 转换计一次 extent 变更，并为分配器实际返回的每个 hole run 计一次分配、插入与转换。mapped 覆写只保留最终 inode 元数据余量，不再随数据块线性增长。该计算仍覆盖最大 extent 深度以及每一级分裂可能触及的既有/新元数据目标，不会用固定值截断。每次变更开始之前，handle 必须保留该操作的增量加上最终 inode 发布的固定余量；容量不足时，只有在前一次 run 完全完成之后才可重启事务，路径局部变更绝不能被中途拆分。跨叶范围移除的整树回退仍使用 truncate 规划器，它根据实际树块、revoke 目标与受影响块组单独估算。

分段写回的返回值遵循「可能部分完成」契约：后续事务失败不会撤销已经提交的持久前缀，也不会重复计算其 delalloc 预留。核心通过 KVFS 向 MappingPages 返回已完成字节前缀，KVFS 回调使用 `Result<usize, (usize, VfsError)>` 直接表达已提交长度，或已完成前缀连同错误，而不把它包进 WritebackRangeOutcome；完全位于该前缀内的 folio 结束写回，而跨越前缀边界的 folio 与剩余后缀保持脏。重新提交时只重试脏后缀，并从实时映射重新判定当前状态。普通可重试错误可以在当前挂载上重试；设备或 JBD2 错误会永久中止当前挂载的日志，恢复路径是在恢复/重挂载之后重新提交，因此不能声称在同一挂载上保证收敛。

`huge_file` 超级块特性表示 inode 可能使用扩展块记账格式；没有 `EXT4_HUGE_FILE_FL` 的普通 inode 仍以 512 字节扇区记录 `i_blocks`，KExt4 可以安全地修改它们。真正设置了该 inode 标志并以文件系统块为单位计数的 inode 仍显式返回不支持。

namei、setattr、写回与 truncate 变更就地更新由 VFS inode 组合持有的 ext4 私有状态；完整 `stat/getattr` 在单个 inode 状态临界区内，通过一个等价于 Linux `struct kstat` 的临时 `Ext4InodeStat`，读取 nlink、size、blocks、mode/owner、rdev 与时间戳。该值不是常驻的，不参与标识，也不是属性缓存。unlink/rmdir/rename 从加锁的 dentry 取得受害者/被移动/被替换的 VFS inode，并把其私有状态显式传给核心，核心在变更期间禁止按 inode 编号重载。因此，VFS 范围的标识表以 `(SuperBlock, inode number)` 为键，保证一个存活标识恰好对应一个 `VfsInode`、一个 `AddressSpace` 与一份 ext4 私有状态副本。

`Ext4SbInfo::timestamp_limits()` 根据文件系统 inode 大小推导共享的 `ktime_types::TimestampLimits`：无法容纳 `i_atime_extra` 的 128 字节 inode 只支持整秒与有符号 32 位秒范围；拥有完整额外时间戳空间的 inode 支持纳秒与扩展纪元。ext4 超级块操作在 fill 期间从已安装的 `Ext4SbInfo` 返回该能力，由唯一的 KVFS `SuperBlock` 持有；桥接层不再存储或转换一份并行的范围结构。VFS 生成当前时间时，先按该能力截断，再用于比较、文件系统回调与常驻发布；原始 inode setter 只存储已经准备好的值。新建 inode 的初始化结构存储完整 `Ext4Timestamp`，并通过与既有 inode 相同的 base/extra 编码器写入 atime、ctime 与 mtime，因此 256 字节 inode 保留纳秒与纪元位，而 128 字节 inode 在磁盘边界被截断为可表示的整秒范围。既有时间戳编码/解码仍按各实际 extra 字段是否存在而截断或校验，作为磁盘格式边界的第二层保护。

挂载时，ext4 fill 操作把文件系统块大小与 extent 格式的 `s_maxbytes` 写入 KVFS `SuperBlock`，而 legacy 位图 maxbytes 只保存在 `Ext4SbInfo` 中；Ext4Inode 通过其组合持有的 ext4 私有状态查询 extent 格式状态。write、truncate、FIEMAP 与 `page_mkwrite` 通过同一辅助函数按该格式状态选择上限，既不复制作一份派生的每 inode maxbytes，也不为上限查询重读 inode 表或取挂载级核心锁。块映射热路径在一个 inode 状态临界区内取得 ext4 flags 与 60 字节的 `i_block` 根；随后 extent 与 legacy 映射器借用这个本地根完成一次 run 查询，避免在直接指针合并循环中反复锁定或复制 `i_block`，且在块设备 I/O 期间不持有 inode 状态锁。

每个 inode 私有状态在互不重叠的逻辑块范围中保存延迟 extent，对应 Linux `ext4_inode_info::i_es_tree` 中的延迟条目，并维护一个等价于 `i_reserved_data_blocks` 的计数。挂载级预留聚合量对应 Linux `s_dirtyclusters_counter`，用于准入与 `statfs()`，而不是第二份 extent 标识。延迟分配准入使用主超级块的空闲块计数器减去 ext4 保留块与核心挂载聚合量。reserve/release/truncate/写回/驱逐只能调用核心范围 API，核心在各自临界区内原子更新 inode 范围、每 inode 计数与挂载聚合量（inode 侧在每 inode 状态锁下，挂载总量在独立的 delalloc 锁下）；在写回结算时，在同一 inode 状态锁下把配额预留转换为已使用、增加已分配块数并移除已结算的延迟预留，因此 `getattr` 读取的已分配量与剩余预留绝不会把同一个块计算两次。桥接层既不读取也不调整任何计数器。该计数器与块组描述符由同一分配/释放变更更新，因此准入与显式 `statfs()` 都直接读取这个常数时间聚合量，无需遍历块组描述符（避免在锁下做 O(groups) 折叠而阻塞全局分配）。目录分配的 Orlov 目标选择同样只读取常数时间聚合量：在分配器锁下一次性取得空闲 inode/空闲块与挂载级目录 inode 总量（对应 Linux `s_dirs_counter`，在挂载时以一次性 O(groups) 折叠播种，之后与每块组 `bg_used_dirs_count` 在同一时点更新），而不在持锁时逐块组折叠。

核心通过 `Ext4StatFsMode` 暴露两种 Linux ext4 总容量约定，但不解析挂载选项字符串：`Bsd` 从超级块总块数中减去第一个数据块与元数据系统区，而 `Minix` 直接使用磁盘上的 `blocks_count`。两种模式共享相同的块组空闲 inode/空闲块聚合，并同样减去保留块与延迟分配挂载聚合量，因此只有 `Ext4StatFs::blocks` 可能不同；`blocks_free`、`blocks_available` 与 inode 统计必须完全相同。该模式由 VFS 上下文选择并管理其生命周期，它从不透明的挂载数据中解析模式并存入单个 `Ext4SbInfo`，对应 Linux `ext4_sb_info::s_mount_opt`；它不放入静态操作表，也不添加包装器。未指定该模式的新挂载默认 `bsddf`；未指定该选项的 reconfigure 保持当前值，只有显式 `bsddf`/`minixdf` 才更新挂载私有状态。Linux 默认启用的正向选项 `user_xattr` 与 `acl` 作为挂载数据兼容拼写被接受，但不为它们创建任何未使用的每挂载字段；`acl` 的语法兼容不会扩大当前 KVFS 的 POSIX ACL 权限语义。

缓冲写在 `FileOperations::write_iter()` 中、于通用写的 inode 数据临界区内应用 inode 格式上限，随后 `write_begin()`（转发到批量的 `batch_write_begin()`）查询核心映射。共享文件写缺页在地址空间失效共享锁与 folio 锁内应用同一上限，然后调用 `page_mkwrite()`。两个入口点都把 hole 块加入同一延迟集合；因此非 `SYNC` 的 FIEMAP 可以统一报告两个写入口产生的 `DELALLOC | UNKNOWN`，无需扫描脏 folio 来猜测分配状态。

FIEMAP 查询通过 inode 操作进入，并复用与 write/truncate 相同的缓存 inode 格式上限：对 extent 格式，从 `(2^32 - 1) << block_bits` 与 `i_blocks` 上限计算；对 legacy 格式，还会计入间接元数据块、`huge_file` 与 `MAX_LFS_FILESIZE` 上限。随后它对请求范围调用只读的 `report_mapping()`；这对应 Linux `ext4_iomap_begin_report()` 通过 `ext4_map_blocks()` 观测 `EXT4_MAP_DELAYED` 的层级，在核心内部把 inode extent 状态范围以 `BlockMappingFlags::DELAYED` 叠加到磁盘空洞上。私有 VFS 转换函数只遍历统一映射结果：普通空洞被跳过，已映射 extent 输出物理块范围，unwritten extent 得到 `UNWRITTEN`，延迟空洞得到 `DELALLOC | UNKNOWN`。legacy 指针映射按连续逻辑/物理块合并，并得到 `BlockMappingFlags::MERGED`，由 kext4 KVFS 层转换为 `FIEMAP_EXTENT_MERGED`。该遍历保留一个待处理 extent，只有在确认查询范围内不存在后续映射之后才添加 `LAST`；当输出容量已满时立即停止，不会错误地标记 `LAST`。

块分配入口点分为两层：`balloc` 中的单块组分配（`allocate_block_run_in_group()`）与 `mballoc` 中的多块组扫描（`allocate_blocks_for_write()`）。只有多块组扫描携带 ENOSPC 重试阀：块组扫描可能因为没有块可选而失败，因为预分配空间占用了它们（位图扫描把这些位视为受保护并排除，而空闲聚合仍把它们计为空闲）；此时它先丢弃若干块组的 space，然后重扫。单块组入口不重试，因为丢弃按块组升序进行，不能保证到达所请求的块组，而全局丢弃只会牺牲其他文件的局部性。重试上界由 `PREALLOC_DISCARD_SEARCH_LIMIT`（3 次搜索）固定：一次丢弃只可能发生在除第一次之外的每次搜索之前，而当一次丢弃返回 0（没有可丢弃的 space）时立即结束，因为重扫结果必然相同。丢弃以整块组为粒度，并按块组升序累积直到达到 `needed`，因此可能超过请求量；`needed == 0` 表示清扫每个持有 space 的块组。不同于 Linux 的 `freed > 0 || discard_pa_seq advanced` 双门控，这里只保留 `freed > 0`：单一分配器 mutex 已经串行化了选择与丢弃，因此不存在其他 CPU 在调用方背后释放空间的情形。只有当「一个健康块组报告无空间」时才发生重试：被几何或描述符预检跳过的块组不会设置该标志，因为丢弃无法改变块组的容量；扫描期间遇到的 `InvalidBlockBitmap` 会被记住，并优先于 `NoSpace` 返回，但它不禁止健康块组在回收之后重试。该阀门自己会取分配器锁，因此必须在扫描的锁定区段之外调用，否则会因重入而死锁。

写回 Hole 分支遵循 Linux `ext4_mb_new_blocks` 的顺序：`consume_prealloc_for_write()` 先复用已注册的 space（命中时只标记被消费的跨度，不做长度归一化，也不消耗预分配预算）；只有未命中时，`normalize_write_allocation_len()` 才计算盈余预算，以 `expected_len = requested` 分配并落盘标记，随后分配锁区段内的诞生钩子（`allocate_blocks_for_write_with_prealloc()`）注册尾部空闲窗口。预算按实际注册的块数递减。

每个 run 之前的物理空间准入遵循同样的拆分：从该 run 的新数据需求中减去已注册 space 能够服务的前缀，并把 extent 树估算按将要插入的 run 来定尺寸，因此命中不会被计为新空间，也不会在消费之前触发预分配丢弃。消费会在分配器锁下重新校验前缀；期间被回收的 space 只会让该 run 走普通分配路径。

## 并发模型

运行时仍需联合修改超级块/块组元数据的变更，目前通过 `Ext4Mount` 内部挂载级 `RwLock` 写 guard 串行化；只读调用与 delalloc 预留可以共享读 guard，后者随后使用独立的预留 mutex。KVFS inode 缓存 mutex 只保护 `New/Live/Freeing` 标识状态；每个缓存槽位使用自己的等待队列，等待发生在缓存 mutex 释放之后，因此一个 inode 的状态变化不会唤醒其他 inode 的 `iget`。ext4 私有状态使用每 inode 的 `RwLock<Ext4InodeState>`，普通元数据读取或变更不会进入其他 inode 缓存。核心内部的元数据缓冲区与 JBD2 事务 handle 仍记录缓冲区所有权、信用消费与 revoke 状态。`writepages()`、两个 VFS `set_len()` 阶段、last-writer 预分配清理与最终驱逐共享 inode 的可睡眠提交 mutex。写回可以在安装好进行中的请求之后释放它。映射变更与释放会先取得它并排空；truncate 在 PageCache 调整与物理释放的全过程中保留它，驱逐在所有释放批次中保留它。先取得 KVFS 数据/失效保护，再取提交保护，然后进入挂载。绝不在持有挂载或 inode 状态 guard 时取得提交保护。

恢复只操作尚未发布的 inode，仍由独占恢复流程保护。进入 PageCache 遍历时不持有挂载级核心 mutex；PageCache 在释放 mapping/folio mutex 之后调用批量写者，批量写者随后短暂取核心写 guard；delalloc 记账由独立的预留 mutex 更新。这样，普通缓存未命中的 `MappingInner -> core` 路径就不会与写回形成反向锁序。FIEMAP 在 VFS inode 共享锁下运行，普通 inode 还额外使用 `writeback_lock` 稳定磁盘映射；核心 `report_mapping()` 只短暂读取延迟 extent 锁，然后查询磁盘映射，并在调用安全输出写者之前释放核心锁。缓冲写与 truncate 使用 inode 数据锁的独占侧；`page_mkwrite` 使用地址空间失效共享锁与 folio 锁，truncate 也使用失效独占侧。这三条路径通过同一延迟集合锁发布映射/预留状态。因此，用户缺页或大输出绝不持有挂载级核心读锁。

### 共享状态与映射保护基础

生产环境仍保留 `Ext4Mount` 的外层读写锁，本阶段不启用跨 inode 的数据 I/O 并行。新增的内部契约是为了以后逐步移除该依赖，而不是把每个 `&mut self` 都变成共享访问。

| 状态/操作 | 本阶段的保护 | 其余前置条件 |
|---|---|---|
| 元数据块读-改-写 | `MetadataWriteAccess::update_bytes` 读取最新字节、执行内存更新并在同一槽位 mutex 下发布；失败时保留旧值与状态 | 回调不得执行 I/O、调用日志或再次访问该缓冲区/缓存 |
| 共享 inode 表发布 | `replace_inode_table_entry` 只把已校验的目标条目合并进最新块；普通 inode、xattr、分配/释放与 orphan-next 路径共享它 | 同一 inode 的逻辑修改仍必须串行化；该机制不提供跨多个 inode 的原子事务 |
| 不可变读取与预热 | `MetadataBuffer` 同时持有字节与该槽位的 Arc；预热 pin 保留到分配器锁释放 | pin 不是权威内容快照，最新字节仍在锁下重读 |
| 回收/遗忘后的槽位移除 | 在缓存索引 mutex 下检查槽位唯一引用、干净、无冻结数据、无字节读者等条件 | 整体失效仍是独占的恢复/生命周期操作，不能与活跃访问并行 |
| 文件映射生命周期 | 每 inode 提交 mutex 串行化准入；truncate 与 VFS 释放边界先排空进行中请求 | 先取 KVFS 失效/数据锁；核心调用方仍提供操作排他 |

分别调用 `snapshot()` 与整块 `replace_bytes()` 不是原子的读-改-写；只有当整块重写已经由既有分配器、目录/extent 操作或挂载排他保证独占时才允许这样做。共享 inode 表不得以此方式发布一整块旧块，否则会覆盖相邻 inode 的新条目。槽位 mutex 与缓存索引之间的关系保持单向：索引可以检查槽位；更新回调不得反向进入索引。提交快照与原子修改使用同一槽位 mutex；事务冻结、有序数据确认与检查点的整体顺序由下文协议保护。

### 事务准入与持久化协调

`MountedJournal::persistence` 是任务上下文中的可睡眠执行 mutex。它覆盖事务冻结、追加、空间压力检查点、home flush、尾部 flush、确认/退役（acknowledgment/retirement），以及首次特性初始化与 syncfs 的最终恢复/orphan 标志更新。内部入口点借用同一 `JournalPersistence` guard，压力回收不会重新获取执行锁。错误必须在执行权释放之前记录日志中止，使下一次持久化请求不会把失败的事务当作已完成；对已经持久化或已退役目标的重复提交会直接成功，不重写磁盘也不再次入队。

`prepare_commit(tid)` 先在事务状态锁下把 running 标记为 closing，禁止新 handle 加入，然后释放状态锁并等待既有 handle 退出。最后一次 handle stop、事务阶段推进与 abort 都会唤醒进度等待者；冻结之后清除 closing 状态，新 handle 可以加入下一个运行中事务。既有 handle 仍可以注册元数据/有序数据并正常停止。等待者不得持有自己的 handle，也不得持有 stop 所需的锁；不允许在保留 handle 的同时嵌套一个等待新准入的 begin。若旧 handle 的完成回调遇到更新的运行中事务，它既不重新提交，也不误报非法事务。当容量预检超出预算时，先封存旧事务，然后提交入口等待其退出；恰好达到上限仍允许加入，单个 handle 超出容量则保留 `NoSpace` 契约。正常的活跃 handle 争用不会以 `JournalBusy` 错误暴露。物理空间准入仍基于分配器的待复用记录，对应事务的复用限制只在持久化成功之后解除；日志协调不复制物理空间状态。

当前锁序与 I/O 边界：

```text
KVFS data/invalidate -> inode writeback -> mount mutation
    -> journal persistence -> short journal/transaction, allocator or buffer state critical section
                         -> device I/O (without holding the short-state guards above)
handle stop -> transaction state -> wake after release (does not acquire persistence)
```

追加与检查点从选择到退役，均由同一执行 guard 保护；检查点使用冻结版本、FIFO 前缀、原始的下一个事务空间预算以及环形备用规则。先进行 home 写回与 flush，然后持久化尾部，最后退役并释放空间；未选中的后缀与恢复证据被保留。`PreserveDuringRecovery` 的追加与同步排空不会释放执行权。显式重放/重置仍是挂载标识发布之前的独占恢复，不与普通访问并发运行；本步骤不创建后台检查点 worker。

生产环境仍保留挂载变更排他以及 `&mut Ext4SbInfo`。`prepare_reservation` 与 `begin` 之间的容量预检/准入仍在同一变更排他内进行，它不是可以脱离该排他的信用票据；分配器/超级块的完整块修改与恢复重载仍遵守原有的排他边界。以后开放数据与同步并发时，必须适配这些调用窗口，不能简单地移除外层 guard。本步骤提供 journal 内部的等待与持久化协议，这不等同于全文件系统元数据并发，也不等同于已经获得端到端性能收益。

N1 已把 journal 映射/超级块、事务引擎与检查点队列钉到同一 `MountedJournal`。N2 将依据后台 commit/checkpoint、inode 写回、元数据缓冲区与块组分配器之间的实际并发关系建立锁序；锁域不按字段分组预先设定。不得在自旋锁下执行块 I/O，也不得在自旋锁下等待 PageCache 或获取可睡眠锁。

### 异步数据写回与元数据完成

`file/async_writeback.rs` 拥有分配准备与延迟的自有 BIO 组装。`file/mapped_writeback.rs` 拥有已初始化映射计划、任务绑定的 BIO 等待与专门化完成。不增长的对齐覆写在挂载读保护下准备。空洞、unwritten extent、追加与部分块在挂载写保护下准备，并为空洞安装 unwritten extent。对直接指针 inode，每个新数据块只在分配器的内存索引中预留。位图扫描器与推测性预分配都会排除它。每个 BIO 退役之后，完成逻辑声明成功前缀、计入配额，并把位图、直接指针与磁盘大小一起发布。inode worker 在每次退出时丢弃剩余 pin，包括准备失败以及早先失败之后成功的 BIO。因此，若系统在发布之前停止，磁盘位图与 inode 仍描述为空洞。

所有准备 handle 都在数据提交之前结束；journal handle 与挂载 guard 都不跨越数据 I/O 等待。准备会改变分配与 unwritten 映射，但不初始化 extent、不推进 `i_disksize`。空间压力可以安全地提交这些变更。之后的准备失败会保留已安装的 unwritten 前缀以便重试，且不从该批次提交任何数据 BIO。

当信用或待复用压力选择事务时，挂载操作在等待日志之前释放挂载状态锁。一旦可 revoke 日志冻结其镜像并预留日志空间，写回也会让出元数据准入。无关 inode 可以在有序数据屏障或日志写期间于下一个事务中打开 handle。持久化之后，在取得挂载状态锁之前重新取得准入，并再次采样信用与物理可用性。信用重启会把前缀大小暂存到 inode 表、停止 handle 并等待冻结事务的屏障与提交。常驻磁盘大小只在持久完成时推进。每 inode 锁在这些等待期间覆盖分配规划与完成。复合命名空间操作在预校验期间保留其变更准入。恢复与不带 revoke 的日志同步执行检查点。

分配复用同步预分配消费、可选盈余注册与 extent 插入。一旦位图与 unwritten extent 拥有某个块，其 delalloc 预留就被释放，以避免重复计费。失败数据的重试复用映射；未分配的空洞保留预留。可选预分配仍遵守待复用准入与实时可写打开计数。

BIO 组装与提交在挂载保护之外运行。单个连续且对齐的 run 取得 PageCache 快照的所有权；多个 run 拥有各自的缓冲区。部分已初始化块需要在挂载保护之外进行同步读/改/写。部分 unwritten 块会进行零填充，包括追加 EOF 之外的尾部。对于块大于缓存页的 extent 文件，inode 队列一次只准入一个批次。其下一次部分读取会观测到之前的写与 unwritten 转换。机会性写回会跳过繁忙 inode。相互独立的 inode 继续提交 BIO。

inode 提交 mutex 串行化准备与发布。本地 mapped 流水线与延迟队列都使用 `MAX_INFLIGHT_BATCHES`（四）；每个 PageCache 批次独立持有至多 31 页。设备回调把结果与缓冲区存入 IRQ 安全的槽位，并排队一个准备好的 `kworkng::WorkHandle`。worker 按提交顺序结算请求。分配/unwritten/增长完成使用有序引擎的 `Completed` 模式：重读实时 extent、注册有序数据 flush 依赖、转换成功写入的 unwritten 范围，并把 `i_disksize` 推进不超过成功前缀。该模式绝不重写数据或分配空洞；它与 `Write` 模式共享信用、事务重启与已提交前缀记账。数据完成不是持久性；提交前数据屏障仍然必需。

KVFS 写回始终选择私有的 DataOnly 策略：分配、unwritten 转换与 i_disksize 发布仍然是必需的，而仅时间戳的元数据属于完整文件同步。写回控制不携带 fsync 意图。数据失败只结算连续的成功前缀。若前缀元数据结算也失败，folio 完成使用已结算长度，同时保留原始设备错误。失败范围保持 unwritten，或保留其旧映射并保持脏。VFS 数据路径不再驱动私有的仅 FullMetadata 数据错误中止分支；真正的元数据/journal 失败仍遵循既有中止策略。真正的准备、提交与完成失败在释放缓存完成或唤醒 folio 等待者之前，都会进入 KVFS 映射与超级块两条错误通道。准备失败不会运行 I/O 后元数据完成。队列容量节流不是 I/O 错误。成功的重试不会抹除未被观测到的失败。

不增长的已初始化覆写会发布 inode 元数据、注册有序数据依赖并结算预留，而不进行通用 extent 转换或事务重启。同步与延迟覆写完成都使用这条路径，并读取当前元数据，因此数据 I/O 期间的时间戳变化得以保留。

准备证明了大小与映射的稳定，因此 FullMetadata 完成只在常驻时间戳为脏时才重写 inode 表条目。每个成功范围仍加入当前事务的有序数据依赖；来自先前已提交事务的屏障无法覆盖之后的 I/O。后续时间戳更新由另一个范围或完整 fsync 暂存。失败与预留结算保留其既有规则。

对齐的 `All` 覆写在提交任务中使用 `BioWait`，不进行完成工作分配或排队。提交保护持续到所有本地完成；BIO 等待不持有挂载 guard。在分配或转换之前排空本地批次，在返回本地流水线之前排空延迟请求。这些转换与生产者排他防止两个上限相加变成八个并发批次。之后的准备/准入失败仍会排空所有先前提交的 BIO 并记录其错误。

`None` 在有界准入之后返回，满时保留脏页；准备元数据 I/O 与部分块读取仍可能等待。`All` 在枚举之前排空旧请求、排空本地批次、释放提交保护，然后等待其延迟序列前缀并 flush 既有完成工作。每次 worker 执行至多处理四个批次，因此后续提交无法无限延长它。truncate、FIEMAP、last-writer close 与驱逐会取得提交保护，并在改变映射或释放块之前排空。worker 不取得提交锁或失效锁。请求会保留 VFS 与私有 inode、超级块以及缓存完成，直到出队并唤醒。同步调用方还会等待任务上下文捕获释放，使最终驱逐无法跨越 shutdown。临时写回检查会在等待提交保护或既有 I/O 之前，为当前映射错误代拍摄快照，然后报告本次过程中记录到的失败，而不消费它们。它们不使用继承未观测历史的打开时样本：成功的重试或干净过程不得把旧的映射错误重新引入 syncfs。每个文件的 fsync/syncfs 游标独立报告其通道的历史；之后的打开仍会继承未观测错误。在所有必需的排空与错误检查运行之后，直接提交错误优先。

范围 fsync 先为其半开字节范围调用 `AddressSpace::write_and_wait_range`，然后为完整同步暂存时间戳，并执行既有 inode journal/设备持久化。空数据范围仍执行文件系统同步；无效的反向范围由 KVFS 在分派之前拒绝。文件系统可以持久化额外元数据。即使既有 All 实现内联完成数据，原始 writepages 仍是一份提交契约；原始写回或通用数据等待单独都不提供持久性。

后台触发、异步 readahead、全局写回节流以及非普通 inode 的精确同步目标仍不在本阶段范围内。

## 设计决策

- ext4 磁盘格式、一致性不变量与 inode 组件由 `kext4` 核心负责；常驻标识、通用属性语义、PageCache 与打开文件引用生命周期仅由 KVFS `VfsInode` 负责。KVFS 通过属性操作访问该组件中唯一的通用属性存储，不维护第二份缓存。
- `kext4` crate 使用 `#![forbid(unsafe_code)]`，unsafe 或设备相关的细节留在核心边界之外。
- 尚未实现的 ext4 格式能力通过显式不支持错误暴露，避免把不完整的格式误挂载为可写。
- KExt4 新的生命周期与 I/O 语义只落在 KExt4 的直接 KVFS 实现中，不保留第二条 ext4 实现路径。
- KExt4 核心只提供依赖 inode 格式的最大文件大小，以及携带映射标志的 `BlockMapping`；Linux FIEMAP ABI、用户指针与输出容量留在 POSIX/KVFS 边界，`vfs` 模块只负责把映射语义转换为 extent。
- `Ext4SbInfo` 保留类似 Linux `ext4_sb_info` 的整体挂载状态；只有拥有独立事务状态机与生命周期不变量的 journal 被聚合为 `MountedJournal`，不会为了代码分组而机械地创建服务。
- KExt4 持有真实的 `BlockDevice`，并通过公共同步适配器提交块读写与 flush；请求、完成通知与 VirtIO 中断队列属于 block/驱动层。KExt4 可以在通用接口可用后合并请求并接入，但不建立私有的驱动旁路。当前事务重启仍需要同步 `flush` 来建立有序数据持久性边界；只有在通用块层提供请求完成/FUA 或等价依赖之后，多事务的数据与提交才能安全流水化，文件系统层不得直接移除该屏障。
- 推测性预分配 space 只是内存记账：它既不在位图中、也不在核内空闲 extent 缓存中预先标记（Linux 会标记 buddy 并要求其跟踪 PA 生命周期），两个索引是唯一记录；space 只在被消费时通过正常分配路径到达位图（Linux 同样只标记被消费的跨度）。代价是该 space 对空闲聚合不可见，因此「聚合值非零但选不出 run」成为正常状态，由 ENOSPC 重试阀处理，而不是改变记账。
- 不实现 `MB_GROUP_PA`：kext4 没有局部性块组 PA 生产者，小于 `EXT4_PREALLOC_MIN_WRITE_BLOCKS` 的请求既不做归一化放大，也不产生盈余，因此小写不注册 space，在 inode PA 未命中时也无需块组级回退。
- 收缩 truncate 会在新 EOF 处裁剪 space，并保留下方的前缀（Linux 在此丢弃整个文件的预分配）：kext4 的 space 携带精确逻辑范围，并有一个必须保持同步的块组孪生条目，而该前缀仍然有效且可用。
- ENOSPC 丢弃以整块组为粒度，不会部分释放某个块组的 space：这保持了简单的不变量「要么整个承诺保留，要么整个范围消失」，避免为单个请求拆散多个块组的连续范围。
- errseq、干净卸载/冻结以及完整故障矩阵依赖最终的后台执行图，统一放在 N3；它们不阻塞 N2 主路径，但仍是替换旧后端之前必须通过的关卡。

## Drop / 资源释放

### 自动写入时间戳的延迟持久化

缓冲写使用 KVFS `generic_file_write_iter_with_prepare` 组合 ext4 大小准入、journal/挂载可写性检查与自动时间戳发布。回调在 inode 数据锁下运行，位于 folio 加锁与用户数据复制之前；零长度或被拒绝的写不更新时间戳。KVFS 在调用该回调之前检查实时的 immutable/append-only 策略，空请求也不例外，因此已打开的配额文件在配额激活期间仍受保护。回调依赖保留的数据锁，在检查格式选择的大小上限之前不重复通用策略投影。共享可写缺页保留 KVFS `file_update_time()`。两个入口都使用 KVFS `current_time()`，它采样 tick 粒度的粗粒度实时时钟，并应用超级块范围与精度裁剪，包括在 `KFEAT_FS_TIMES=n` 时。该特性不会禁用 VFS 写时间或显式时间戳更新；适配器的可选时间戳辅助函数不得用 epoch 值替代这些更新。对于普通文件的自动 mtime/ctime 更新，`InodeOperations::update_time` 检查 journal 可写性，然后在一个常驻状态写锁下比较并更新两个字段及其脏位。KVFS 既不读取旧快照，也不重新发布回调结果。未变化的值保留既有脏状态与超级块时间戳精度。其他时间戳更新使用 KVFS `generic_update_time`（默认回调也使用它），只发布经 `setattr` 确认的字段。显式 setattr/utimensat 保留其日志化变更路径。

`prepare_buffered_write` 在不取 inode 状态锁的情况下，依据原子发布的 inode flags 与调用方提供的上限裁剪请求，并通过一次状态锁下的常驻对读取来发布自动时间戳；只有当采样的粗粒度时间戳不同时才进入写区段。`Ext4Mount` 保留挂载发布之前建立的不变时间戳/位图大小能力、huge-file 特性与 journal 标识。缓冲准入通过该保留标识读取实时日志中止投影并检查 VFS 可写性；它在持有 inode 数据锁时不获取挂载保护。

当文件没有可撤销权限、4 KiB extent 块在两个 EOF 之下均已初始化、且常驻 mtime 与 ctime 已与当前 VFS 时间戳一致时，单 folio 缓冲覆写可以并发执行。单个打开写者若能立即取得权限锁，则使用普通准入，从而在无竞争文件上省去额外的映射检查。KVFS 数据 guard 在整个写期间稳定大小与映射。常规 folio 锁为重叠拷贝排序。时间戳变化、分配、追加或跨 folio 的请求走普通独占写路径。

write-begin 先在 inode 状态保护下检查既有的已初始化范围缓存。一个受支持的 extent inode，若在可见大小与磁盘大小之下都拥有完整的已初始化块、且没有延迟预留，则不需要映射查找或分配。即使 journal 持久化占用挂载，这个命中也可以继续。KVFS 数据保护（对可写缺页则是失效保护）排除 truncate 与 fallocate；映射变更会在 inode 状态锁下使缓存证明失效。缓存未命中、空洞、unwritten extent、部分 EOF 块与扩展仍保留受挂载保护的映射与预留校验。folio 未命中仍使用正常的后端读取。不新增缓存或同步请求状态。

每次 inode 表变更先捕获待处理时间戳，并在自身显式字段修改之前合并它们；暂存之后只确认被捕获的值，而在 I/O 期间再次变化的字段保留其最新内存值与脏状态。xattr 与零链接变更遵循同一规则；扩展额外 inode 字段不会用旧磁盘值覆盖尚未持久化的自动时间戳。暂存失败不会确认脏字段。

完整 fsync 会写回数据写回之后仍为脏的时间戳，然后提交日志；即使 fdatasync 已经清理了所有 folio，该步骤仍会执行。映射的纯数据覆写可以只 flush 数据，不为时间戳开启新事务。KVFS `write_inode` 钩子为 syncfs/卸载写回仅元数据脏的 inode；有链接 inode 的最终驱逐也会先暂存时间戳。时间戳在内存中立即可见与在磁盘上持久化是两个独立阶段；后台 inode 写回不在本次变更范围内。

### Fsync 数据等待与事务推进

每个 fsync/fdatasync 调用方完成自己的 PageCache 写回与进行中数据等待。完整 fsync 在选择 inode 元数据事务目标之前还会暂存待处理时间戳。不存在 inode 请求队列或分配的 fsync 批次：事务状态拥有提交进度，MountedJournal 串行化持久化。已被其他调用方提交的目标无需重复日志提交。较晚的数据代仍需要一次设备 flush。没有跟踪目标的 inode 保留保守的挂载范围回退。

KVFS 在文件系统回调之后检查每个打开文件独立的错误游标。并发的完整/纯数据请求保留各自的元数据意图与数据等待；较早调用方已完成的扫描无法满足较晚调用方的脏数据。既有提交排他与 truncate/close/驱逐排空保护映射变更。这移除了请求批处理，同时不添加后台提交 worker，也不放宽当前挂载/持久化锁序。

命名空间移除在修改目录条目之前校验 inode 的数据回收格式。`unlink`、`rmdir` 与覆盖式 `rename` 在链接计数降为零时分配一个 orphan 文件槽位，orphan 文件满时使用 legacy 链表；移除仍有其他硬链接的普通 inode 不分配 orphan 条目。在最后一个 VFS 引用释放之前，inode 位图与数据保持已分配。

已分配的元数据/数据块通过日志化位图辅助函数释放。inode 删除路径先切断目录可达性，并用 orphan 文件或 legacy 回退保护零链接清理；若 inode 有外部 xattr 块，它先释放该块或递减其引用计数并清除 `i_file_acl`/`i_blocks`，然后截断 extent 后端数据、清理 inode 元数据，最后释放 inode 位图条目。

运行时 kext4 KVFS 层在最后一个可写文件 `release()` 且无延迟数据预留时，只清理 `i_disksize` 之外的已初始化遗留映射（崩溃恢复场景的垃圾）；unwritten 预分配跨 close 存活，只在 truncate 或删除时释放（真正落地的 punch hole 也会回收它；posix 层当前的 PUNCH_HOLE 写零模拟不释放块，而是把 unwritten 转换为已初始化）。来自 fallocate 的 unwritten 与 Linux 磁盘语义一致：`ext4_release_file()` 只丢弃 mballoc 的内存预留（pa），不丢弃 extent 条目；kext4 同样只在 close 时通过 `release_preallocs()` 回收内存中的写回推测性预留（`prealloc_space.rs`），因此跨 close 存活的磁盘 unwritten 只来自 fallocate 本身，并在 truncate 或删除时释放。写回推测性预留（`normalize_write_allocation_len` 产生的盈余，上限为 `EXT4_MAX_PREALLOC_BLOCKS`，4MB@4K）从不物化为磁盘 unwritten extent：它只注册内存 space、从不触碰位图，并在崩溃/卸载/close 时留下零磁盘残留，与 Linux 写回推测性预留一致（对 extent 树不可见，close 时归还），因此 `st_blocks`/df 不会与 Linux 产生偏差；其收益是 fallocate 的 unwritten extent 在重新打开之后的后续写中就地转换，避免重新分配。close 不会额外强制普通脏 PageCache 写回；数据写回由 `fsync`/`syncfs` 与通用写回路径处理。当最后一个 `VfsInode` 引用消失时，超级块钩子先丢弃 PageCache/剩余 delalloc 记账，然后对由 nlink=0 inode 组合持有的 ext4 私有状态调用最终驱逐。KVFS 在钩子之前完成 `Live -> Freeing`，因此清理期间不存在普通 VFS 能力；三阶段核心 API 始终借用该 `VfsInode` 组合持有的同一私有组件；它不返回可逃逸的驱逐 token 或其他类型的 inode handle。完成之后，KVFS 精确删除旧缓存条目并唤醒同编号 `iget`。nlink 非零 inode 的缓存驱逐不释放磁盘 inode；之后的 `iget` 可以从仍已分配的磁盘 inode 构造新的私有组件。

推测性预分配 space 的回收依附于文件/inode 生命周期与写回结算。最后一个可写 close 只在不存在 delalloc 预留时才丢弃该文件的所有 space；有预留时则保留它们，让写回结算或驱逐回收（Linux `ext4_release_file()` 的 `i_reserved_data_blocks` 门控）。写回结算在预留归零且不存在可写打开之后回收（Linux `ext4_da_update_reserve_space()` 在 `i_reserved_data_blocks == 0 && !inode_is_open_for_write` 时）；可写打开门控是实时写者计数，在结算点读取。VFS 只在 release 钩子返回之后才递减该计数，因此与递减竞争的结算仍会观测到可写打开并保留 space；之后的结算或驱逐会回收它们。不保留每 inode close 状态，因此重新打开 inode 的写者按其当前计数判定。当文件仍以写方式打开时，本次写回产生的 space 留待后续写回运行复用。驱逐在检查 nlink 之前丢弃每个 space，包括 nlink 非零的缓存驱逐：块组侧孪生持有其所有者的强引用，漏掉丢弃会让条目比所有者对象活得更久。没有 space 的 inode 通过每 inode 映射的叶锁检测为空，避免为一次空回收去取分配器 mutex；本次写回的诞生在该检查之前完成，同 inode 的诞生/消费由写回锁串行化，close/驱逐被本次结算持有的挂载锁阻塞，因此此处的空结果不可能漏掉本次调用注册的 space。每个回收点只更新内存索引并把块归还到可分配池，不进行磁盘写或日志信用；块在被消费之前绝不会在位图中标记，因此没有可回滚的磁盘状态。

恢复不创建常驻 inode 表。在挂载/VFS 标识尚未发布时，它通过 orphan 感知的解码取得临时私有状态，并复用普通 truncate 或零链接驱逐。若清理失败，则保留恢复证据，并阻止该文件系统被视为成功挂载。

## 配额文件存储与同步

`src/quota.rs` 实现 `kquota::QuotaIo`，使用一个借用的 `Ext4QuotaIo`，其中包含共享的 `Ext4SbInfo` 借用与可选的、可变的 `JournalHandle` 写权限。活跃 handle 的 extent、inode 与 xattr 编辑会变更其既有的加锁状态；挂载准入、恢复与提交保留独占生命周期访问。写上下文提供调用方的事务；读上下文没有 handle。这个临时适配器不拥有挂载、文件注册表或配额状态。超级块的 `QuotaInfo<Arc<VfsInode>>` 保留每个后端 inode，I/O 借用该 inode 的 `Ext4Inode` 组件。

配额读取直接映射块并读取元数据缓存，因此尚未检查点的日志化 payload 在检查点之前即可见。读取会按 EOF 截断、跨文件系统块并清零空洞/unwritten 映射。写必须能放入一个文件系统块。新映射恰好分配一个块，不做推测性预分配；unwritten 映射初始化为零。payload、extent、位图与 inode 大小变更进入调用方的 journal handle。inode 大小元数据只在增长时置脏；已映射覆写需要一个 payload 信用。普通 PageCache/有序数据写回不携带活跃配额文件内容。写者在配额 I/O 之前准入事务，并在完整格式操作之后完成或中止它。短缺检查在每次 payload 变更之前，使用既有 extent/inode 信用上界加上其 payload 块。物理准入必须覆盖每个 payload/extent 分配，并且在 inode 元数据可能置脏时还要覆盖 `inode_extra_isize_allocation_blocks(inode)`。extra-isize 迁移可能分配一个外部 xattr 块；扩展 journal handle 提供信用，但不准入物理分配。调用方在打开 handle 之前使用既有 `metadata_journal_for_allocation` 边界；存储适配器绝不启动嵌套准入。

`Ext4SuperOperations::sync_fs` 取得挂载写排他，锁定规范配额状态，在有界 handle 中写入每个已获取且为脏的 dquot，写入脏文件信息，然后排空文件系统日志并执行检查点。有序缓存游标会越过失败记录并在尝试后续条目时保留首个错误。非活跃的脏 dquot 报告 `EIO`，而不进行配额文件 I/O；获取（acquisition）拥有初始化及其较大的事务。这不添加持久脏队列。原生读写错误在转换为 VFS 错误之前经过 `fail_metadata_mutation`。格式损坏即使在发布之前也会中止日志；未发布更新的普通错误会停止 handle 而不中止它；发布之后的错误使用既有中止边界。仍会尝试最终文件系统同步。锁序为挂载状态然后配额状态；后端 I/O 使用已借用的状态，不能重新获取挂载。

内部 user/group/project 配额文件由解码后的超级块 inode 编号选择。激活在加载任何 class 之前校验 user inode 3、group inode 4 与非保留 project 范围；畸形标识报告 EUCLEAN。它们的规范 VFS 引用只存在于 `SuperBlock::quota_info` 中。`Ext4SbInfo` 保留指向该所有者的弱反向引用；inode 组件不镜像配额状态，也不持有另一份文件系统引用。命名空间查找在查询 inode 缓存之前拒绝内部配额标识。配额文件块分配按同一磁盘标识豁免，避免递归计费。

挂载在 orphan 清理之前启用用量记账。恢复获取通过 journal 准入与 handle 完成传播外层恢复策略，保留证据直到整个清理完成。干净的只读挂载不加载配额文件，也不执行记账写。恢复可以临时启用受支持的记账，然后在发布只读挂载之前释放记录与文件并排空日志。只读重挂载在暂停记账之前排空写回，并在有界事务中释放缓存记录。在钉住其实时 inode 快照之后，暂停在不持有挂载变更保护的情况下等待更早的 inode 驱逐。暂停保留规范配额文件与 class 信息；只有最终 shutdown 才卸载它们。读写初始化失败会恢复暂停状态，使之后的重新挂载可以重试。常驻 inode 构造与只读打开不获取所有者记录，也不要求可写日志。读写重挂载恢复保留的配额 class，而不为只读常驻 inode 获取所有者；只读重挂载准入已经排除了可写文件描述。可写打开初始化其所有者，而命名空间、元数据、xattr、truncate 与驱逐变更在 journal 准入之前初始化其受影响的所有者。

所有者记录在普通 inode 操作取得预留/分配器锁之前，于独立的已准入事务中初始化。格式提供其最大不同块写上界。每个被触及的 1-KiB 配额块都可能占用一个独立的文件系统块，包括 EOF 之下复用的空洞。因此物理与 journal 准入覆盖每个被触及配额块在受支持 extent 深度下的一次分配与 extent 插入，外加 inode extra-isize 迁移。重写已由 handle 拥有的块不消耗额外 journal 信用。命名空间创建在 inode 位图变更之前初始化新所有者。inode 与物理块策略在分配之前对缓存记录计费、撤销未成功的准入、对部分 run 进行调节，并在与位图变更相同的 handle 中日志化脏用量记录。丢弃一个共享外部 xattr 引用会释放该 inode 所有者的计费，即使物理块仍为其他 inode 保持已分配。Fallocate 使用同一分配策略，并为每个批次预留所有者记录写回信用。原始位图操作保留其物理角色。至多四个受影响 inode 为一次普通变更贡献 user/group/project 记录信用。

物理分配、预留声明与释放会在 inode 状态锁下，与缓存的配额记录一起更新常驻 inode 的已分配扇区。块分配器在分配失败或返回较短 run 时退还两个计数器。extent 与外部 xattr 更新在与元数据变更相同的事务中持久化常驻块计数；配额后端 inode 仍维护自己的块计数而不对自身计费。外部 xattr 分离与共享块替换在释放旧引用或分配其替换之前，在挂载变更保护下校验 inode 扇区计数并约束配额记录。驱逐在发布 orphan 状态之前执行同样的校验。普通文件 `stat` 在已分配扇区之外还包含延迟分配预留，而持久化的 inode 块计数只包含已分配空间。

每个常驻 inode 在变更之前把其 user、group 与 project 记录绑定到配额缓存。绑定会导入 inode 既有的延迟预留，所有权变更会以新所有者发布新记录。新分配的目录与符号链接 inode 在其初始事务中绑定已经获取的记录。延迟分配准入在持有既有 inode 状态锁时更新缓存预留，位于分配器/delalloc 聚合锁之前。它不执行配额文件 I/O。范围校验与 inode 计数器溢出检查先于配额与挂载准入。准入之后，extent 与计数器发布不能返回错误。挂载准入失败会退还配额，而不替换准入错误。通用物理分配入口在选取预分配 hint 或空闲 run 之前准入配额。两种结果都在分配成功时声明重叠的预留，并移除对应的 inode/挂载预留；之后的写回结算只释放仍然存在的预留。发布之后的分配或数据 I/O 失败遵循 journal 中止/恢复策略。分配回滚保留分配错误，并单独报告清理失败，对致命清理错误中止日志。截断与驱逐释放实际用量；失效释放预留。Chown 先在原所有者下执行可选的 extra-isize 扩展。然后使用完整的已分配扇区与未结预留原子地准入两个新所有者，日志化旧/新记录，并持久化所有权变更。扩展失败不能发布新的常驻所有者。

最终 VFS shutdown 在普通 inode 写回与 dcache 驱逐之后调用 `put_super`。配额停用先排空所有实时 inode I/O 队列，并在挂载变更保护之外 flush 其完成捕获；失败的普通写回可能留下了另一个 inode 仍在进行中的完成。Ext4 在有界事务中释放每个缓存记录、停用一个 class，并把其保留文件归还给挂载所有者。挂载所有者在丢弃文件之前结束变更保护；核心辅助函数私有于配额集成。最终的日志排空持久化结构性释放变更。写回状态与保留文件在该作用域内分别返回，因此错误不能阻止解锁文件释放或处理后续 class。日志中止之后，最终停用在无 I/O 的情况下使 class 缓存/信息失效；返回原始错误，磁盘恢复标志与已提交日志证据保持完整。不引入复制的文件注册表、脏队列或并行用量计数器。

`usrquota`、`grpquota` 与 `prjquota` 为内部配额文件选择限额执行。没有磁盘 QUOTA 特性时，它们通过 VFS 配额操作授权外部配额文件激活。记账与限额随后一起加载。Project 配额要求磁盘 project 特性。当父级具有 project-inherit 标志时，新子级继承 project ID；目录也继承该标志。链接与重命名进入此类目录时要求匹配的 project ID。改变 inode 的 project ID 会在发布新标识之前，一并转移其已分配空间、延迟分配预留与 inode 计费。受 project 限额约束的目录通过 `statfs` 报告其可用资源。

异步分配与映射完成写回事务在其既有 journal 准入边界预留所有者记录信用。配额声明共享 unwritten 分配事务，已完成的覆写复用既有分配而不再次计费。

## 配额控制与外部文件

`src/vfs/quota.rs` 实现共享配额操作表。syscall 适配器拥有命令校验、凭据检查与 ABI 转换；文件系统拥有后端文件准入、事务与 inode 策略。不引入并行的控制状态对象或文件注册表。挂载策略掩码由 `Ext4SbInfo` 保留；用量、执行与暂停保留在既有 `QuotaInfo` class 状态中。

外部激活要求同一超级块上的普通文件以及一个配额挂载选项。激活会排除文件数据变更、撤销已映射访问、排空写回、使缓存内容失效，并在加载其头部之前把常驻 inode 标记为 `NO_QUOTA`。直接元数据 I/O 使用既有 journal 适配器。持久 immutable/no-atime 标志保护该文件免受普通访问。磁盘属性变化时，常驻 inode 发布其对应的运行时行为标志，同时保留独立更新的配额排除状态。既有的可写 inode 在激活返回之前获取其记录。

配额同步会排空文件与配额写回、对日志执行检查点，并使外部配额文件页失效，使配额工具观测到当前磁盘记录。停用会排空延迟分配、在有界事务中释放记录、卸载保留文件，并恢复外部文件策略。引用在原生挂载保护之外释放。只读暂停保留文件，并在可写重挂载时恢复记账。最终 shutdown 使用相同的外部文件清理，在日志中止之后保留保护。

可写重挂载在一个分离的 `QuotaInfo` 中准备缺失的内部配额头，保留后端 inode 而不启用记账或改变其 `NO_QUOTA` 策略。然后它在可写校验、`QuotaReconfigure` 准备与 `FsContext::commit_reconfigure` 全程持有原生挂载变更保护与超级块配额锁。被接受的申请会安装准备好的 class、恢复既有 class、改变限额执行，并在没有进一步可失败操作的情况下发布 statfs/挂载选项。被拒绝的申请保持所有这些设置不变；分离的文件所有者在挂载/配额保护之外释放。之后的中止会保持超级块只读，而不会追溯拒绝已经应用的重挂载。

记录获取先在没有写权限的情况下加载规范缓存。既有记录不需要物理增长准入；缺失记录在激活之前保留格式的有界树增长准入。管理查询使用相同的获取语义，包括创建缺失记录。Grace 更新以有界 journal 信用覆写既有头部，且无物理增长准入。ABI 限额与标识在变更之前校验。资源能力绕过（resource-capability bypass）在配额集成边界处从当前用户调用方选择；内核写回消费既有预留，而不独立获取用户权限。

外部配额激活先把该文件作为配额元数据读取之前，排除缓冲变更、撤销既有映射、flush 其脏页并同步文件系统。普通写与共享写缺页参与超级块生命周期准入，该准入排除激活、写者初始化、预留排空与 class 拆除。

停用会在释放之前停止 class 记账并分离常驻 inode 记录。未结预留留在其 inode 上，并在后续激活时导入；已经在进行的驱逐会在记录释放之前完成。只读暂停则要求预留被排空。在最终记录/树/空闲链表/头部更新之后，它提交、检查点并 flush 元数据域，然后卸载后端文件。在文件数据排他下，它随后使实时映射/缓存状态失效、恢复外部 inode 策略，并在再次准入普通写之前排空该策略更新。

### 通用选择与缓冲接收

既有 inode 提交 mutex 覆盖 TOWRITE 选择、扫描、队列准入以及未发送批次的完整回滚。worker 不获取它。回调借用与扫描器相同的 WritebackControl；WritebackPass 中不保留 mode 拷贝或节流标志。NONE 下的满队列会把被拒绝的批次计为跳过，并在返回 WouldBlock 之前丢弃其所有者。ALL 等待准入。通用准备会等待/重新校验被选中的繁忙 folio，因此移除了选择之前的入口级队列排空。退出仍会等待有限队列前缀并 flush 完成捕获，覆盖旧的干净所有者与分离所有者。映射提交保留其较早分配的元数据排空。

write_end 在单页写的已复制 folio 锁下结算 delalloc 预留并发布已接受的 i_size；批处理 run 则通过 `BatchedWriteOperations` vtable 在解锁状态下结算，不发布大小，只释放 `batch_write_begin` 新创建的预留单位。其快路径不进行缓存/生命周期等待。短接受与拷贝失败的 rollback 等待在该锁释放之后发生。完整写与完整批处理 run 在解析文件系统私有 inode、超级块、挂载或块大小之前，就从预留结算返回；这些对象只在需要释放未被接受的预留尾部时才用到。单页完成把非空已接受末尾传给地址空间大小辅助函数，后者读取 inode 当前大小并在 inode 数据锁下发布增长。完成请求只包含其准备好的范围与已拷贝计数。通用写者在准入之前校验该范围的排他末尾，完成计数保持在该范围内。短写与取消只释放其 token 拥有的未接受尾部。通用扫描按 folio 采样实时 EOF，并独立于完成前缀计费尝试的工作。既有 inode、extent 与排队 I/O 生命周期所有者保持不变。

## 用户 inode flags

既有 ioctl/fileattr 链读取用户可见的 ext4 flags，并持久化 nodump、no-atime、project-inherit、immutable 与 append-only 变更。KVFS 使用当前凭据检查所有权/CAP_FOWNER 与 CAP_LINUX_IMMUTABLE。在引入写保护之前，它撤销映射 PTE、flush 脏数据，并在标志发布全程保持失效排他，同时保留干净的缓存 folio。NodeFlags 从唯一的 ext4 flag 值派生，因此旧文件描述也能看到新策略。
