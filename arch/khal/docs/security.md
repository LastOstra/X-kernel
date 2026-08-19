# khal — 安全与可靠性分析

## 信任模型

`khal` 是硬件能力 facade：`khal::irq` 不拥有 generic IRQ state，
`khal::power` 不拥有 system transition、SMP 或设备生命周期状态。它信任：

- `kcpu` trap dispatch 只在正确异常上下文调用 `irq_handler()` / `nmi_handler()`；
- `kspin::NoPreempt` 能覆盖进入 `kirq` 的 adapter 调用区间；
- `kirq` 维护 IRQ state、NMI table、dispatch 和 completion 不变量；
- 终止编排在进入 `halt()` / `power_off()` 前已经完成设备/syscore 关停与其它 CPU stop；
- `kplat::SysCtrl` 的唯一平台 provider 正确实现相应终点且不返回。

## 外部边界 / 攻击面

1. **trap dispatch 边界**
   `kcpu` 通过 registered trap handler 进入本模块。错误 trap 分类会把 normal IRQ
   与 pseudo-NMI 语义混淆。

2. **平台终点边界**
   `halt()` 进入架构 CPU wait/idle 指令；`power_off()` 进入 PSCI、SBI 或平台
   MMIO/PIO。错误 provider 或错误命令会导致系统不关机、错误断电或重启。

`arch/khal` facade 不直接处理用户指针、DMA buffer、设备 MMIO 或文件/网络数据；
power provider 中的 MMIO/PIO 位于各 `platforms/kplat-*` crate。

`arch/khal/src/irq` 当前没有本地 `unsafe` 代码块。相关 unsafe 边界位于：

- `kcpu` trap/汇编入口；
- 平台中断控制器 backend 的 MMIO/PIO/汇编屏障；
- `karch::stop_cpu()` 的架构指令与平台 power provider 的 MMIO/PIO/firmware 调用；
- `kiface` generated linkage。

## 内存安全不变量

- `khal::irq` 不保存 `IRQ_STATE` 或 `NMI_TABLE`，避免与 `kirq` 形成重复活跃 state。
- `NoPreempt` guard 必须覆盖整个 `kirq::handle_irq()` / `kirq::handle_nmi()` 调用。
- `halt()` / `power_off()` 的签名必须保持 `-> !`；平台调用意外返回时必须进入
  `karch::stop_cpu() -> !`，不能恢复普通内核执行。
- HAL 终点不得访问 process、VFS、driver 或 system-transition state。

## 线程安全

`khal::irq` adapter 不引入新的共享 mutable state。并发控制主要由：

- `NoPreempt` 保护 trap adapter 执行区间；
- `kirq` 内部 lock 模型保护 IRQ core state；
- `kiface` 单实现接口连接 platform/backend provider。

`khal::power` 不引入共享 mutable state。system transition 的互斥与 SMP stop 的
确认属于上层 owner；HAL 只执行调用者已经选择的终点。

## 威胁分析

| 编号 | 威胁 | 触发条件 | 影响 | 缓解 |
|------|------|----------|------|------|
| T-01 | trap adapter 未禁用抢占 | handler 直接调用 `kirq` 而无 `NoPreempt` | hardirq exit 后调度边界错误 | `irq_handler()` / `nmi_handler()` 创建 `NoPreempt` |
| T-02 | generic IRQ API 重新经由 `khal::irq` 导出 | 调用方把 HAL adapter 当公共 IRQ core | crate 边界退化，后续扩展回到 HAL | `khal::irq` 不 re-export `kirq::*`，调用方直接依赖 `kirq` |
| T-03 | `IPI_IRQ` 移入 `kirq` | generic core 依赖 `kbuild_config` | crate 边界污染、特性耦合 | IPI 调用方直接使用 `kbuild_config::IPI_IRQ` |
| T-04 | x86 helper 回流到 `khal::irq` | HAL adapter 再次暴露 APIC vector policy | crate 边界退化，驱动绕过 `kirq` MSI resource | `khal::irq` 不提供 MSI-X/APIC helper；x86 APIC 只实现 `kirq::MsiBackendIf` |
| T-05 | `HALT` 与 `POWER_OFF` 映射到同一终点 | 重新引入统一 `shutdown()` 或 mode 不明确 | 用户可见语义错误，HALT 意外断电 | `SysCtrl` 以两个 `-> !` 方法编码封闭终点集合 |
| T-06 | HAL 终点越层执行清理 | power provider 访问 process/VFS/driver | owner 顺序重复或遗漏，终止不可审计 | HAL 仅执行当前 CPU halt 或平台 power-off，清理由 system transition 编排 |
| T-07 | 其它 CPU 尚未停止就进入平台终点 | 调用者绕过 `kipi::stop_other_cpus()` | HALT 后远端仍运行，power-off 前存在并发状态修改 | `SysCtrl` rustdoc 明确调用前置条件，SMP stop 由独立 owner 提供 |

## 故障模式与影响分析（FMEA）

| 编号 | 故障模式 | 局部影响 | 系统影响 | 检测/缓解 |
|------|----------|----------|----------|-----------|
| F-01 | `kirq::handle_irq()` 返回前 `NoPreempt` 过早释放 | lifecycle/dispatch 上下文错误 | 调度状态异常 | adapter guard 生命周期覆盖整个调用 |
| F-02 | 调用方仍使用 `khal::irq` generic API | 编译失败 | 暴露未迁移调用点 | `rg "khal::irq"` audit + Make/Kconfig build |
| F-03 | trap handler 未链接 | CPU IRQ/NMI 无法进入 `kirq` | 平台无法处理中断 | platform build 覆盖和 trap registration 检查 |
| F-04 | firmware/MMIO power-off 调用返回 | 平台未执行断电 | 当前 CPU 可能继续运行 | provider warning 后进入 `karch::stop_cpu() -> !` |
| F-05 | `halt()` 实现触发平台断电 | provider 复用 power-off 路径 | HALT ABI 语义错误 | 每个平台提供独立 `halt()`，只停止当前 CPU |

## 故障管理

`khal::irq` adapter 本身不处理 recoverable IRQ 错误；`kirq` 负责注册失败、
unknown IRQ/NMI warning 和 completion 管理。adapter 返回 `kirq` handler 的布尔结果。

power endpoint 没有 recoverable 返回值。平台断电请求意外返回时记录 warning 并
停止当前 CPU；是否重试、回退或报告系统级失败不在 HAL 中保存额外状态。

## 隐私分析

`khal` 不处理用户数据。IRQ adapter 只处理 trap vector，power facade 只选择平台终点。

## 已知限制

- IRQ core 威胁模型见 `arch/kirq/docs/security.md`。
- HAL 本身不保证设备或其它 CPU 已关停；该前置条件由 system transition 保证。

## 审计清单

- `khal::irq` 是否仍只作为 adapter/facade，不新增 IRQ state。
- trap handler 是否在调用 `kirq` 前创建 `NoPreempt`。
- `khal::irq` 是否没有重新导出 generic `kirq` API。
- x86 APIC helper 是否仍未回流到 `khal::irq`。
- `halt()` / `power_off()` 是否继续保持不同且不可返回的语义。
- 平台 power-off 失败回退是否只停止当前 CPU，不返回普通执行。
- HAL 是否仍不依赖 process、VFS、driver 或 system-transition state。
