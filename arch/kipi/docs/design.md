# kipi — 设计文档

## 定位

`kipi` 是 X-Kernel 的跨 CPU 协调模块，向上提供：

- 通用 IPI 回调投递与广播；
- I-cache 跨核失效的实现绑定；
- TLB shootdown 的跨核通知与确认协议；
- 系统终止前对其它 CPU 的停核请求与确认。

它位于 `kirq::notify_cpu()` 之上、调度器和页表实现之旁，为内核中
“需要让别的 CPU 立刻执行一小段本地操作”的场景提供统一入口。

## 背景

内核中有三类典型的跨核需求：

1. 让指定 CPU 或一组 CPU 在中断上下文中执行一个短回调，例如 I-cache flush。
2. 在页表修改后通知其它 CPU 丢弃本地 TLB 项，并等待确认，避免旧映射继续生效。
3. 在系统进入最终 HAL 终点前停止其它 CPU，并确认它们不再执行任务或处理中断。

这三类需求都依赖 IPI，但约束不同：

- 通用回调更关注投递、排队和广播语义；
- TLB shootdown 更关注发布顺序、确认协议、并发安全和等待行为；
- CPU stop 是一次性终止协议，目标确认后进入不可返回的架构停核。

`kipi` 将它们放在同一 crate 中，复用同一 IPI 向量，但把协议状态分层管理。

## 范围

涉及的源文件：

```text
arch/kipi/
├── src/
│   ├── lib.rs
│   ├── event.rs
│   ├── queue.rs
│   ├── icache.rs
│   └── tlb.rs
└── Cargo.toml
```

其中：

- `lib.rs`：对外 API、每 CPU 事件队列、IPI handler；
- `event.rs`：单播/广播回调模型；
- `queue.rs`：每 CPU FIFO 队列；
- `icache.rs`：I-cache 跨核 flush 的 crate interface 实现；
- `tlb.rs`：TLB shootdown 发布、IPI 发送、确认和等待协议。

## 架构

`kipi` 把“CPU stop 协议”“TLB shootdown 协议”和“通用事件投递”叠加在同一个
IPI handler 中，并按终止性和一致性要求确定处理优先级：

```text
发起 CPU
   │
   ├─ run_on_cpu / run_on_each_cpu
   │      ├─ 向目标 CPU 的 IPI_EVENT_QUEUE 入队回调
   │      └─ notify_cpu(...)
   │
   ├─ tlb::flush_remote
   │      ├─ 发布 request slot / pending epoch
   │      └─ notify_cpu(...)
   │
   └─ stop_other_cpus
          ├─ 固定发起 CPU，并发布 CPU_STOP_INITIATOR
          ├─ 快照已初始化的其它 CPU
          ├─ 逐核 notify_cpu(...)
          └─ 等待 IPI_QUEUE_READY 清零确认（最多 1 秒）
                     |
                     v
目标 CPU IPI handler
   │
   ├─ CPU stop requested?
   │      └─ 发布确认后进入 karch::stop_cpu() -> !
   │
   ├─ tlb::handle_shootdown()
   │      ├─ fast path: 检查 pending epoch
   │      └─ slow path: 扫描 request slots，flush 并 ack
   │
   └─ 处理 IPI_EVENT_QUEUE 普通回调
```

这里有四个核心状态面：

- **每 CPU 事件队列**：存放通用回调，FIFO 执行；
- **每发起 CPU request slot**：存放 TLB shootdown 请求；
- **每目标 CPU pending epoch**：为 TLB handler 提供 O(1) fast path gate；
- **CPU stop initiator**：标识唯一发起 CPU；其它 CPU 直接把共享 IPI 解释为终止请求。

## 调用约束 / 执行上下文

### 通用 API

- `init()` 必须在对应 CPU 上初始化本地 IPI 队列后才能接收远程投递。
- `run_on_cpu()` / `run_on_each_cpu()` / `run_on_each_cpu_via_ipi()` 只能在
  `kirq::notify_cpu()` 可用后使用。
- 回调必须足够短，不应依赖长时间阻塞语义；它们最终在 IPI handler 上执行。
- `stop_other_cpus()` 只能用于不可逆的系统终止路径。调用前，上层必须阻止新的
  跨 CPU 工作；它不依赖 current process，也不睡眠。函数内部禁用抢占以固定发起
  CPU，并最多自旋等待确认 1 秒。

### 执行上下文

- `ipi_handler()` 运行在中断上下文，不可睡眠。
- `run_on_each_cpu()` 在当前 CPU 上同步执行一次广播回调，在其它 CPU 上通过
  IPI 上下文执行。
- `run_on_each_cpu_via_ipi()` 则连当前 CPU 也走队列和 IPI handler 路径。

### TLB shootdown 约束

- TLB shootdown 依赖所有 AP 已经启动，`mark_all_cpus_started()` 之后才会真正发 IPI。
- `flush_remote()` 在发布 request slot 的生命周期内禁用抢占，防止同一 CPU 上的
  另一个任务复用相同 slot。
- 用户页表 shootdown 的目标集合由调度路径维护的 mm-owned residency 提供；
  `flush_remote()` 只消费快照，不在 flush 结束后重建或 reset residency。

## 状态机

### IPI 事件队列

通用回调没有复杂状态机，单个事件生命周期为：

```text
创建 Callback / MulticastCallback
    -> 入目标 CPU 队列
    -> 发送 IPI
    -> 目标 CPU pop_one()
    -> 执行回调
    -> 销毁
```

系统 CPU stop 不进入普通回调队列，而是在共享 IPI handler 入口作为终止协议处理：

```text
CPU_STOP_INITIATOR = CPU_STOP_NO_INITIATOR
    -> 首个发起 CPU compare_exchange 为自己的逻辑 CPU ID
    -> 向目标快照逐核发送 IPI
    -> 目标 CPU 在 handler 入口观察到 initiator != self
    -> 目标 CPU: IPI_QUEUE_READY = false（Release，作为确认）
    -> karch::stop_cpu()（不可返回）
```

`CPU_STOP_INITIATOR` 同时表达“一次性 stop 已开始”和“哪个 CPU 必须继续运行”；它不
会回退，因为被停止的 CPU 不存在对应的恢复生命周期。共享 IPI 没有独立 reason
payload，因此目标必须根据 initiator ID 区分“自己是协调者”还是“自己应停核”。

### TLB shootdown request slot

每个发起 CPU 持有一个 request slot，生命周期为：

```text
inactive
   -> try_activate()
   -> clear_targets / mark_target
   -> publish(request_seq, vaddr/flush_all)
   -> bump 目标 CPU pending epoch
   -> send IPI
   -> wait for per-target ack
   -> deactivate()
```

如果同一 CPU 在 slot active 期间再次进入 `flush_remote()`，不会立刻重入复用，
而是设置 `needs_retry_full_flush`，由外层在本次请求结束后补发一次全局 retry。

## 算法流程

### `run_on_cpu`

1. 校验目标 `LogicalCpuId` 是否在配置范围内且存在于逻辑 CPU 映射中。
2. 若目标是当前 CPU，直接本地执行回调。
3. 若目标是远程 CPU，检查其 IPI 队列是否已初始化。
4. 将回调压入目标 CPU 的 `IPI_EVENT_QUEUE`。
5. 调用 `kirq::notify_cpu(kbuild_config::IPI_IRQ, Specific(...))` 发 IPI。

### `run_on_each_cpu`

1. 校验所有远程 CPU 队列已准备好。
2. 当前 CPU 同步执行一次回调。
3. 其余 CPU 入队单播化后的回调。
4. 通过 `AllButSelf` 发广播 IPI。

### `ipi_handler`

1. 先读取 `CPU_STOP_INITIATOR`；若 stop 已开始且当前 CPU 不是 initiator，立即确认
   并进入不可返回的架构停核。
2. 若无需停核，调用 `tlb::handle_shootdown()`。
3. 最后循环消费本 CPU 队列中的普通 IPI 回调。

这个顺序是刻意设计的：CPU stop 是终止协议，不能等待旧回调或分配资源；TLB
shootdown 属于页表一致性协议，优先级又高于普通跨核回调。

### `stop_other_cpus`

1. 建立 `NoPreempt` 守卫，固定当前逻辑 CPU；以 `CPU_STOP_INITIATOR` 的 CAS 发布
   initiator ID 并建立一次性终止边界。
2. 从 present CPU 中选取已初始化 IPI 队列的其它 CPU，形成本地目标快照。
3. 逐核发送 IPI，不分配 callback，也不访问目标事件队列。
4. 目标 CPU 在 handler 处理其它工作之前，以 `Release` 清除自己的
   `IPI_QUEUE_READY`，随后进入
   `karch::stop_cpu()`。
5. 发起 CPU 以 `Acquire` 观察确认；1 秒后仍未确认的目标逐一记录 warning，
   然后按 Linux `smp_send_stop()` 的 best-effort 语义返回给终止编排层。

### `tlb::flush_remote`

1. 获取当前 CPU 的 active request slot，并禁用抢占。
2. 根据目标 `KCpuMask` 生成不含自己的目标数组。
3. 分配新的 `request_seq`。
4. 标记目标 CPU，发布 `(request_seq, vaddr | flush_all)`。
5. 为每个目标 CPU bump `pending epoch`。
6. 发送 IPI。
7. 等待每个目标 CPU 将 `acked_seq_by_cpu[target]` 推进到该 `request_seq`。
8. 释放 active slot；若期间检测到同 CPU 嵌套请求，则补发 full retry flush。

### `tlb::handle_shootdown`

1. 读取当前 CPU 的 `pending_epoch`，与本 CPU `LAST_HANDLED_PENDING_EPOCH` 比较。
2. 若未变化，直接返回，不扫描所有 slots。
3. 若有变化，遍历所有发起 CPU 的 request slots。
4. 对每个 slot：
   - `Acquire` 读取 `published_seq`；
   - 若该 request 目标包含当前 CPU 且尚未 ack，则执行本地 `flush_tlb(...)`；
   - 更新对该发起 CPU 的 ack。
5. 把本次入口时看到的 `pending_epoch` 记为已处理值。

## 并发模型

### 通用 IPI 队列

- 队列是 **每 CPU 独占消费、远程生产** 模型。
- 远程 CPU 通过 `remote_ref_raw(...).lock()` 入队。
- 当前 CPU 只在本地 IPI handler 中 `pop_one()`。
- 队列锁使用 `SpinNoIrq`，因为会被 IPI handler 触达。

### TLB request slot

- 每个发起 CPU 一个 slot，避免多个 initiator 共享同一个全局 pending 位。
- slot 发布通过 `published_seq: Release` 完成，消费端通过
  `PublishedShootdownRequest` 在 `Acquire` 后读取其余字段。
- `ActiveShootdownSlot` 把“抢占关闭 + slot active”绑定成一个守卫类型，
  防止调用者忘记成对维护这两个约束。

### Fast path gate

- `PENDING_EPOCH_BY_CPU[target]` 是 **每目标 CPU 的单调计数**。
- 每次对某个目标 CPU 发布 shootdown 请求，先 publish request，再 bump epoch，
  再发 IPI。
- 目标 CPU 的 `handle_shootdown()` 先比较 epoch，避免普通 IPI 也 O(CPU_NUM)
  扫描全部 request slots。

这里用单调计数而不是布尔 `pending`，是为了避免多个 initiator 并发发布时的
丢事件窗口。

### CPU stop 确认

- `CPU_STOP_INITIATOR` 以配置 CPU 数量作为“尚未开始”的哨兵；其
  `compare_exchange(AcqRel/Acquire)` 同时对应 Linux 的 `stop_in_progress` 与
  `stopping_cpu` 语义，只保存共享 IPI 必需的 initiator 身份，不引入通用 shutdown
  phase 或重复 CPU 状态。
- 发起端从读取当前 CPU ID 到完成确认等待始终持有 `NoPreempt`，避免任务迁移后把
  旧 CPU 漏出目标集合，或把新的当前 CPU 错当成 stop 目标。
- 目标在 handler 入口以 `Acquire` 读取 initiator；stop 检查先于 TLB 和普通队列，
  因而终止不依赖堆分配、队列容量或历史回调完成。
- `IPI_QUEUE_READY` 原本就表达“该 CPU 可以接收通用 IPI 回调”；目标停核前将其清零
  同时是准确的能力撤销和完成确认，不再增加一份重复 online/stop flag。
- 发起 CPU 保存 `KCpuMask` 目标快照，避免把从未启动的 present CPU 当作等待对象。

## 设计决策

### 为什么 IPI 队列和 TLB 协议共用一个 IPI 向量

优点：

- 避免为每类跨核控制流单独申请中断向量；
- 统一 `kirq::notify_cpu(kbuild_config::IPI_IRQ, ...)` 用法；
- 让 IPI handler 成为单一跨核控制入口。

代价：

- handler 必须区分 TLB 协议和普通回调；
- TLB 路径需要 fast path gate，避免普通 IPI 也走完整 slot 扫描。

### 为什么 TLB shootdown 采用“每发起 CPU 一个 slot”

旧的单全局 slot 设计会让不同 initiator 的并发请求互相覆盖或互锁。  
按 initiator 分 slot 后：

- 请求身份变成 `(initiator_cpu, request_seq)`；
- 远程 CPU 对每个 initiator 分别 ack；
- 不同 initiator 可以并发发布，而不会共享同一个 completion 状态。

### 为什么把发布协议封成 `PublishedShootdownRequest`

`is_flush_all` 和 `published_vaddr` 的读取依赖 `published_seq` 的
Release/Acquire 链。直接在调用点散落 `Relaxed` load 容易让维护者误改顺序。

把它收进一个“已发布请求视图”类型后，协议边界变成显式的：

- 先通过 `load_published_request()` 建立 Acquire；
- 再通过视图读取其余字段。

### 为什么 `notify_cpu()` 的发布顺序契约下沉到中断控制器实现

“先发布普通内存中的请求状态，再发送 IPI”是 IPI 原语的契约，不只是
TLB shootdown 的私有需求。  
因此 `IntrManagerIf::notify_cpu` 明确要求各架构后端保证
publish-before-notify 语义，而不是在单个调用点散落 fence。

### 为什么停核不放进 HAL `halt()` / `power_off()`

HAL 终点只负责当前 CPU 或平台的最终动作。跨 CPU 请求、确认和超时诊断属于
`kipi` 已有的 SMP 协调 ownership；由 system transition 在进入 HAL 前调用，
不会让平台实现依赖调度、进程、VFS 或 driver 生命周期。

### 为什么 CPU stop 不是普通 IPI callback

普通 callback 的语义是“排队后最终执行”，会受队列容量、已有工作和堆分配影响；
CPU stop 的语义则是“目标一旦处理共享 IPI 就立即退出普通执行”。因此 stop request
是 handler 的一等状态，并在 TLB 和回调之前检查。唯一新增的原子状态保存 initiator
ID，既完成一次性串行化，也解决共享 IPI 无 reason payload 时的目标判定，没有为
终止路径复制队列、online mask 或 shutdown phase。

## Drop / 资源释放

- 通用回调的生命周期由 `Callback` / `MulticastCallback` 自然管理；
- 广播回调通过 `Arc` 克隆，再在目标 CPU 上转换成一次性 `Callback`；
- `IpiEventQueue` 中的事件在 `pop_one()` 后被消费；
- `ActiveShootdownSlot` 通过 `Drop` 自动清除 active 状态，防止异常路径遗留 slot 占用；
- CPU stop 不创建 callback 或队列资源；目标在停核前显式撤销本 CPU 的 IPI 接收
  能力，发起 CPU 只等待这项确认；
- `kipi` 本身不拥有跨 CPU 长生命周期的内存池或设备资源，主要资源都是
  per-CPU 队列和原子状态。
