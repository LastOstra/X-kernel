# kseccomp - 设计文档

## 定位

`kseccomp` 是 seccomp(2) 的 classic-BPF 过滤器执行引擎与 `struct seccomp_data`
快照模型，是"能跑 dockerd 默认 seccomp profile"的必要组成部分。它只承担
cBPF 程序解释、决策优先级与数据布局三件事，**不**持有线程/进程状态、不读用户
内存、不参与 syscall 分发。

相关 crate 的职责边界：

```text
ksyscall (sys_seccomp)  ->  读取用户 sock_fprog，调用 kseccomp 构造过滤器
                          ->  存到 kprocess::Thread.seccomp()
kseccomp                 ->  纯解释器：run(SockFilter[], SeccompData) -> u32
kprocess::Thread         ->  持有 SeccompContext（mode + filter chain）
dispatch_irq_syscall     ->  syscall 入口先 evaluate_seccomp 再分发
```

## 架构

```text
用户态 sock_fprog
   │  (ksyscall 逐条拷贝 sock_filter)
   ▼
SeccompFilter::new()  ── 校验 BPF_MAXINSNS/空程序
   ▼
Thread.seccomp()   (AppendFilter / SetStrict)
   ▼
syscall 入口构建 SeccompData{nr,arch,ip,args[6]}
   ▼
run(program, data.bytes)  ── cBPF 机器（A/X/M[0..16]）
   ▼
Action::from_ret ── highest_priority ── Decision{Allow,Errno,KillProcess,KillThread,UserNotif,Trace,Unsupported}
```

## 范围

- `SeccompData`：按 Linux `include/uapi/linux/seccomp.h` 布局的 64 字节快照，
  由 `SeccompData::new` 一个入口构造，保证 `nr/arch/ip/args` 偏移自洽。
- `run`：classic-BPF 解释器，支持 LR/感LD 与 `LDX` 的 IMM/ABS/IND/MEM/LEN、
  ST/STX、ALU（ADD/SUB/MUL/DIV/OR/AND/LSH/RSH/NEG/MOD/XOR）、JMP
  （JA/JEQ/JGT/JGE/JSET，源 K 或 X）、RET（K 或 A）、MISC（TAX/TXA）。
- `SeccompFilter::new`：`BPF_MAXINSNS` 上限与空程序拒绝。
- `Action::from_ret` / `highest_priority`：链式过滤器按 Linux
  `seccomp_run_filters` 的优先级合并。
- strict 模式：`kprocess` 用 `linux_sysno::Sysno` 生成架构正确的白名单
  BPF 程序（read/write/_exit/rt_sigreturn），复用同一 `evaluate` 引擎。

## 设计决策

- **解释器纯函数化**：所有不合法指令、越界 load、除零都以
  `SECCOMP_RET_KILL_THREAD` 兜底，绝不"宽容放行"，对齐 Linux"非法过滤器不能
  静默放行 syscall"的行为。
- **RET 保留全 32 位**：action 与 errno/data 低 16 位一起返回，决策解码（
  `Action::from_ret`）时才用 `SECCOMP_RET_ACTION_FULL`/`DATA` 拆分。
- **KILL_PROCESS 用全宽比较**：0x80000000 超出 `SECCOMP_RET_ACTION` 掩码，
  `from_ret` 先按 `SECCOMP_RET_ACTION_FULL` 匹配 kill/errno/trace 等。
- **strict 白名单按 arch 生成**：避免硬编码 x86 号；用 `Sysno::read/write/
  exit/rt_sigreturn` 让 aarch64 与 x86_64 都正确。
- **TSYNC 兄弟线程广播**：`set_filter` 在 `TSYNC` 置位时把调用线程的
  整个 context 继承给同进程已发布线程（`kprocess::scheduler::process_tasks`）。

## 调用约束 / 执行上下文

- `run`/`SeccompFilter::new`/`highest_priority` 为纯计算，可在任意上下文调用。
- `SeccompContext` 用 `SpinNoIrq` 保护 mode 与 filter 链：syscall 入口每次
  评估都加锁遍历，链长即过滤器个数，属 syscall 热路径；不在中断上下文安装
  过滤器（安装只在 sys_seccomp 中发生）。

## 边界与非目标

- 不实现 `SECCOMP_RET_USER_NOTIF` / `SECCOMP_GET_NOTIF_SIZES` /
  `SECCOMP_RET_TRACE`（枚举为 `UserNotif`/`Trace`，syscall 层映射为
  `ENOSYS`，fail closed）。
- 不做 cBPF→内核 eBPF 翻译或 verifier；逐指令解释即可满足容器默认 profile。
- `TRAP` 动作当前视为不可执行，返回 `ENOSYS`（同 `GET_ACTION_AVAIL` 语义）。