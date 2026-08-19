# khal — 设计文档

## 定位

`khal` 是架构无关的硬件能力 facade。本文重点记录两个容易发生 ownership
越层的边界：`khal::irq` trap-entry adapter 与 `khal::power` 平台终点。
通用 IRQ core 位于 `kirq`；系统终止编排与 SMP 停核不属于 HAL。

相关职责为：

- 注册 `IRQ` / `NMI` trap handler；
- 在进入 `kirq` 前建立 `NoPreempt` 执行约束；
- 将 `halt()`、`power_off()` 和 SMP bring-up 能力转发到唯一的 `kplat::SysCtrl`
  provider。

## 范围

```text
arch/khal/src/
├── lib.rs          # khal::power facade 与 crate exports
└── irq/
    ├── mod.rs      # adapter helper exports only
    └── manager.rs  # trap handlers

platforms/kplat/src/sys.rs              # SysCtrl capability contract
platforms/kplat-*/src/power.rs          # 各平台 halt / power_off provider
```

generic IRQ state、descriptor、dispatch、NMI table、lifecycle hooks 和
`IntrManagerIf` contract 由 `arch/kirq` 文档描述。

## 架构

```text
kcpu trap dispatch
    |
    `-- khal::irq
            |-- #[register_trap_handler(IRQ)]
            |-- #[register_trap_handler(NMI)]
            |-- NoPreempt guard
            `-- kirq::{handle_irq, handle_nmi}
```

普通 IRQ API 调用路径应直接进入 `kirq`，不经过 `khal::irq` facade。

系统终止路径按 ownership 分层：

```text
system transition
    -> driver/syscore shutdown
    -> kipi::stop_other_cpus()
    -> khal::power::{halt, power_off}()
    -> kplat::SysCtrl provider
    -> 当前 CPU halt / 平台 power-off
```

HAL 只拥有最后一跳，不读取 process、VFS、driver 或 system-transition 状态。

## 调用约束 / 执行上下文

- `irq_handler()` 与 `nmi_handler()` 只能由架构 trap dispatch 调用。
- 两个 handler 都先创建 `kspin::NoPreempt`，再调用 `kirq`。
- `irq_handler()` 调用 `kirq::handle_irq()`；hardirq lifecycle enter/exit 和
  IRQ completion 顺序由 `kirq` 负责。
- `nmi_handler()` 调用 `kirq::handle_nmi()`；NMI raw-hwirq dispatch 语义由
  `kirq` 负责。
- `khal::irq` 自身不保存 `IRQ_STATE` 或 `NMI_TABLE`，避免两个活跃 IRQ core。
- `halt()` 与 `power_off()` 都是不可返回的终点，调用方必须已完成设备/syscore
  关停与其它 CPU stop；两者不允许在普通可恢复控制流中调用。
- `halt()` 停止当前 CPU 并保持平台供电；`power_off()` 请求平台断电，若固件或
  虚拟平台调用意外返回，则退化为停止当前 CPU。

## 并发模型

`khal::irq` adapter 只有短生命周期的 `NoPreempt` guard，不持有全局 IRQ state。
IRQ shared state、NMI table 和 lifecycle hooks 的锁模型都在 `kirq` 内部维护。

`khal::power` 不新增共享 phase/state/lock。system transition 的串行化由上层 owner
负责，SMP stop 的一次性状态和确认协议由 `kipi` 负责。

## 设计决策

### 为什么保留 `khal::irq`

trap handler registration 依赖 `kcpu::excp::register_trap_handler`，并且进入
`kirq` 前需要由 HAL adapter 建立 `NoPreempt` 执行约束。因此 `khal::irq`
继续存在，但不再承载 generic IRQ API 或 x86 MSI-X vector helper。

### 为什么 x86 MSI-X helper 不在 `khal::irq`

MSI-X vector allocation、APIC destination selection 和 MSI message composition
属于 IRQ core/backend 边界。当前由 `kirq::MsiBackendIf` 定义 backend contract，
由 `drivers/x86-apic` 实现；`khal::irq` 不再暴露 APIC id 或裸 CPU vector。

### 为什么 `IPI_IRQ` 不进入 `kirq`

`IPI_IRQ` 来自 Kconfig 生成常量。`kirq` 必须保持不依赖 `kbuild_config`，所以
IPI 调用方直接使用 `kbuild_config::IPI_IRQ` 并调用 `kirq::notify_cpu()`。

### 为什么拆分 `halt()` 与 `power_off()`

Linux 的 `kernel_halt()` 与 `kernel_power_off()` 最终进入不同 machine terminal。
旧 `shutdown()` 无法表达“CPU 停止但保持供电”与“平台断电”的差异，也迫使
`reboot(HALT)` 和 `reboot(POWER_OFF)` 汇入同一终点。`SysCtrl` 现在用两个明确的
不可返回方法表达这组封闭语义，不增加额外 mode 字段或 wrapper 对象。

### 为什么 HAL 不负责停止其它 CPU

平台终点不应依赖通用 IPI 队列或系统生命周期。`kipi` 已拥有跨 CPU 投递、
目标队列 readiness 与确认所需的 execution context，因此 SMP stop 留在 `kipi`；
上层 system transition 负责先调用它，再选择 HAL 终点。
