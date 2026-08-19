# kipi — 安全与可靠性分析

## 信任模型

`kipi` 不是用户态边界模块，它的主要调用者是内核中的页表、I-cache 和
跨 CPU 协调逻辑。信任关系如下：

```text
内核调用者
   │
   │ safe API: run_on_cpu / run_on_each_cpu / run_on_each_cpu_via_ipi
   │           stop_other_cpus
   │           page_table::TlbFlushIf / karch::IcacheFlushIf
   │
   v
┌──────────────────────────────────────────────────────────┐
│                           kipi                           │
│  ┌──────────────┐  ┌──────────────────┐  ┌────────────┐ │
│  │ IPI 队列路径 │  │ TLB 协议状态路径 │  │ CPU stop   │ │
│  └──────────────┘  └──────────────────┘  └────────────┘ │
└──────────────────────────────────────────────────────────┘
   │
   │ kiface / raw per-cpu refs / IRQ backend
   v
平台中断控制器与 CPU 本地执行上下文
```

默认信任前提：

- 调用者在正确的执行阶段使用 `kipi`，即目标 CPU 的本地队列已初始化；
- 平台 `notify_cpu()` 实现满足 publish-before-notify 契约；
- `ipi_handler()` 能在目标 CPU 上被正常投递和执行；
- system transition 在调用 `stop_other_cpus()` 前已经阻止新的跨 CPU 工作。

## 外部边界 / 攻击面

`kipi` 不直接接收用户态输入，但它确实跨越了若干高风险边界：

1. **中断控制器边界**  
   通过 `kirq::notify_cpu()` 与 GIC/APIC/SBI 等后端交互，依赖其
   IPI 投递和发布顺序正确。

2. **per-CPU 原始引用边界**  
   使用 `remote_ref_raw()` / `current_ref_mut_raw()` 访问每 CPU 队列，
   依赖“目标 CPU 的本地队列已经初始化”这一前提。

3. **页表一致性边界**  
   `tlb.rs` 与 `page_table`、`memspace` 的一致性协议耦合，
   一旦请求发布、ack 或重试逻辑出错，可能导致旧 TLB 项继续生效。

4. **中断上下文边界**  
   `ipi_handler()` 和 TLB shootdown handler 运行在不可睡眠上下文中，
   不能持有会阻塞的锁，也不能执行长路径。

5. **回调边界**  
   广播/单播回调由其他 CPU 提供并在目标 CPU 上执行。`kipi` 只保证投递，
   不验证回调逻辑本身是否适合在 IPI 上下文运行。

6. **终止边界**
   `stop_other_cpus()` 会永久撤销目标 CPU 的 IPI 接收能力并令其停核。错误时机或
   错误调用者会造成不可恢复的系统可用性损失，因此只允许 system transition 使用。

本模块不直接涉及：

- 用户内存或用户指针；
- DMA 缓冲区；
- 网络/文件系统外部输入；
- FFI。

## unsafe 代码清单

### 1. `IPI_EVENT_QUEUE.remote_ref_raw()` / `current_ref_mut_raw()`

位置：

- `arch/kipi/src/lib.rs:237`
- `arch/kipi/src/lib.rs:295`
- `arch/kipi/src/lib.rs:347`
- `arch/kipi/src/lib.rs:375`

不变量：

- 目标 CPU 必须存在于逻辑 CPU 映射中；
- 目标 CPU 的本地 IPI 队列必须已经初始化；
- 当前 CPU 访问 `current_ref_mut_raw()` 时只能操作自己的本地槽位。

防护：

- 对外 API 在远程入队前显式检查 `IPI_QUEUE_READY`；
- 当前 CPU 路径只从本地 handler 访问当前槽位。

### 2. `LAST_HANDLED_PENDING_EPOCH` 的原始 per-CPU 访问

位置：

- `arch/kipi/src/tlb.rs:365`
- `arch/kipi/src/tlb.rs:371`

不变量：

- 只能访问当前 CPU 的本地 slot；
- 不能把别的 CPU 的 epoch 缓存错误地写入当前 CPU 本地状态。

防护：

- helper 只暴露“当前 CPU 读/写”接口，不提供跨 CPU 写路径。

### 3. 平台 `notify_cpu()` 中的内联汇编屏障

位置：

- `drivers/irq/src/gicv2.rs:167`
- `drivers/irq/src/gicv3.rs:86`
- `drivers/irq/src/riscv.rs:83`

不变量：

- 屏障必须覆盖“请求状态已写入普通内存”到“IPI 被目标 CPU 观测”之间的顺序；
- 否则目标 CPU 可能先响应 IPI，再看见旧 request 状态。

防护：

- `IntrManagerIf::notify_cpu` 现在把该契约写成接口要求；
- AArch64 / RISC-V 后端已在发送路径显式补 barrier。

## 内存安全不变量

以下不变量对 `kipi` 的健壮性和内存安全都关键：

1. **每 CPU 队列必须先初始化再被远程访问**  
   `remote_ref_raw()` 没有运行时恢复能力，前置条件错了就是逻辑错误。

2. **TLB 请求必须先 publish，再允许目标 CPU 看到 IPI**  
   否则目标 CPU 可能跳过 request，发起 CPU 永久等不到 ack。

3. **同一发起 CPU 的 request slot 在 active 生命周期内不可被另一个任务复用**  
   这由 `ActiveShootdownSlot` 的 no-preempt guard 维持。

4. **TLB shootdown 不能在 flush 路径内重建 residency 状态**  
   residency 由调度切换路径维护；flush 路径只允许消费一个保守快照。

5. **pending epoch 只能作为 fast path gate，不能替代真实 ack 协议**  
   epoch 只决定“要不要扫描”，真正的完成条件仍是 `acked_seq_by_cpu`。

6. **CPU stop 的 readiness 清零必须发生在架构停核之前**
   `Release` 清零与发起端 `Acquire` 观察构成确认；一旦确认可见，目标 CPU 不能再
   返回普通 IPI handler 或继续执行任务。

7. **CPU stop 发起者在协议期间必须保持在同一逻辑 CPU**
   `CPU_STOP_INITIATOR` 既排除唯一发起者又标识其它 CPU 的终止请求；从读取当前 CPU
   到完成等待的 `NoPreempt` 守卫防止迁移破坏目标集合。

## 线程安全

### 通用 IPI 队列

- 每个目标 CPU 的队列是多生产者、单消费者模型；
- 生产者通过 `SpinNoIrq` 串行化入队；
- 消费者只在目标 CPU 的 IPI handler 上 pop。

### TLB shootdown

- `REQUEST_SLOTS` 按发起 CPU 分片，避免 initiator 间共享单个全局 pending 状态；
- `acked_seq_by_cpu` 按目标 CPU 维度记录确认进度；
- `PENDING_EPOCH_BY_CPU` 只是降低无关 IPI 的扫描成本，不改变协议正确性；
- `needs_retry_full_flush` 用于同 CPU 嵌套请求的兜底补发，避免直接重入复用 slot。

### CPU stop

- `CPU_STOP_INITIATOR` 是一次性原子门槛，并保存唯一 initiator 的逻辑 CPU ID；
- initiator 在整个快照、通知和等待期间持有 `NoPreempt`；
- 目标 CPU 在 IPI handler 处理 TLB 或普通回调之前撤销 `IPI_QUEUE_READY`，然后进入
  不可返回的 `karch::stop_cpu()`；
- 发起 CPU 只读取目标 readiness，不持有队列锁等待，也不在自旋期间睡眠。

## 威胁分析

| 编号 | 威胁 | 触发条件 | 影响 | 缓解 |
|------|------|----------|------|------|
| T-01 | 目标 CPU 在观察到 request 状态前先处理 IPI | 平台 `notify_cpu()` 缺少发布屏障 | TLB shootdown 丢失，发起 CPU 自旋等待 | 在 IRQ backend 中定义并实现 publish-before-notify 契约 |
| T-02 | 同一 CPU 上两个任务重入复用同一个 request slot | `flush_remote()` 生命周期内允许抢占 | request 状态被覆盖，可能死锁或漏 flush | `ActiveShootdownSlot` 绑定 no-preempt 与 active slot |
| T-03 | 普通 IPI 共用同一向量导致无意义全表扫描 | 每次 IPI 都无条件扫描 TLB slots | 高频无关 IPI 造成 O(CPU_NUM) 热路径开销 | per-target `pending_epoch` fast path |
| T-04 | 调用者把不适合中断上下文的逻辑作为回调广播到其它 CPU | 回调内部睡眠、拿大锁或跑长路径 | IPI handler 延迟、锁顺序问题、可用性下降 | `kipi` 文档约束回调必须适合该执行上下文；模块不兜底 |
| T-05 | 队列未初始化前被远程入队 | AP 尚未执行 `init()`，但已经成为 IPI 目标 | 通过原始 per-CPU 引用访问未就绪槽位 | API 显式检查 `IPI_QUEUE_READY`，失败返回 `TargetCpuNotReady` |
| T-06 | 终止路径在新跨 CPU 工作仍可产生时停核 | system transition 未先封住生产者 | 新回调留在已停 CPU 队列，调用者永久等待或系统状态不一致 | `stop_other_cpus()` 合约要求先阻止新工作；后续终止编排负责调用顺序 |
| T-07 | 目标在发布确认后又返回普通执行 | `stop_current_cpu()` 的架构终点意外返回或未屏蔽本地异常 | 发起端误判 CPU 已静止，平台终点与远端并发访问内存 | `karch::stop_cpu() -> !` 在各架构屏蔽本地中断/异常并循环停机 |
| T-08 | stop initiator 在目标快照或等待期间迁移 | 终止协议读取当前 CPU 后仍允许抢占 | 漏停旧 CPU，或把实际 initiator 纳入目标 | `NoPreempt` 覆盖 initiator 发布、目标快照、通知和确认等待 |
| T-09 | stop 请求被普通 IPI 工作延迟或资源失败 | 把 stop 表达成需分配、入队的普通 callback | 队列满、分配失败或旧回调阻塞导致目标继续运行 | stop 是 handler 入口的一等协议状态，不分配并先于 TLB/回调处理 |

## 故障模式与影响分析（FMEA）

| 编号 | 故障模式 | 局部影响 | 系统影响 | 检测/缓解 |
|------|----------|----------|----------|-----------|
| F-01 | 目标 CPU IPI 队列未初始化 | `run_on_cpu` / 广播失败 | 相关跨核操作无法执行 | 返回 `KipiError::TargetCpuNotReady` |
| F-02 | IPI 队列塞满 | 当前回调无法投递 | 局部控制流失败，上层需自行恢复 | 返回 `QueueFull` |
| F-03 | 目标 CPU 长时间不 ack TLB request | 发起 CPU 自旋等待 | 页表修改路径停顿，可能表现为系统卡住 | 超时后记录 warning，保留现场用于诊断 |
| F-04 | pending epoch 未同步更新 | 目标 CPU fast path 直接返回，不扫描 slots | 单测或协议调用错误时出现假阴性 / 卡住 | 正式路径由 `flush_remote()` 封装；单测通过 helper 同步更新 |
| F-05 | callback panic | 当前回调中止 | 进入全局 kernel panic 终止策略 | 回调合约禁止 panic；`kipi` 不在中断上下文捕获或恢复 unwind |
| F-06 | 目标 CPU 未确认 stop | IPI 丢失、目标关中断或卡在不可抢占路径 | 发起 CPU 无法证明全部其它 CPU 已静止 | stop 投递不依赖分配或队列；最多等待 1 秒，逐核 warning，并按 Linux best-effort 语义返回终止编排层 |

## 故障管理

- 通用 IPI 投递路径以 `Result` 返回错误，而不是静默失败；
- TLB shootdown 的主要失败模式不是 `Result`，而是“目标 CPU 不 ack”，因此采用
  自旋等待 + 超时 warning 的诊断模型；
- 同 CPU 嵌套 TLB 请求不直接 panic，而是设置 `needs_retry_full_flush` 并在当前请求结束后补发；
- 对平台 IPI 顺序语义的要求被写入接口契约，避免隐式依赖散落在调用点；
- CPU stop 不依赖 callback 分配或目标队列容量，也不无限等待失联目标：超时后保留
  逐核诊断，由上层继续最终终止。

## 隐私分析

`kipi` 不处理用户隐私数据，也不直接接触用户缓冲区、文件内容或网络载荷。  
它处理的内容主要是：

- CPU ID；
- 回调对象；
- TLB shootdown 协议状态；
- 诊断日志中的地址和 request 序号。

需要注意的是，诊断日志可能包含虚拟地址或 CPU 拓扑信息，因此仍应视为内核内部调试信息。

## 已知限制

- 通用 IPI 回调和 TLB shootdown 共用一个 IPI 向量，设计上要求 handler 顺序稳定；
- TLB shootdown 在等待 ack 时采用自旋，不适合极长延迟目标；
- `kipi` 只保证跨 CPU 投递，不保证回调本身适合在 IPI 中断上下文运行；
- CPU stop 只有普通 IPI 路径，没有 Linux AArch64 的 NMI 二次 stop 尝试；失联目标
  只记录 warning，最终平台 power-off 仍可能让全部 CPU 断电；
- `pending_epoch` 只是性能优化门槛，不是完整协议状态，因此测试若直接操作内部 slot，
  必须同步更新该 gate。

## 审计清单

- 检查所有新增 `notify_cpu()` 调用点是否依赖 publish-before-notify 语义。
- 检查是否有任何路径在 `ActiveShootdownSlot` 生命周期内进入可能睡眠的代码。
- 检查任何新测试若手工构造 request slot 状态，是否同步更新 `pending_epoch`。
- 检查新的广播回调是否真的能在 IPI handler 上下文执行，而不会睡眠或长时间占用 CPU。
- 检查新平台 IRQ backend 是否兑现 `IntrManagerIf::notify_cpu` 的顺序契约。
- 检查 `stop_current_cpu()` 是否始终先发布 readiness 清零，再调用不可返回的
  `karch::stop_cpu()`。
- 检查 `stop_other_cpus()` 是否从读取 initiator CPU 到等待结束始终禁止抢占。
- 检查 `ipi_handler()` 是否始终在 TLB shootdown 和普通回调之前处理 CPU stop。
- 检查 `stop_other_cpus()` 的新调用点是否位于终止编排中，并已阻止新的跨 CPU 工作。
