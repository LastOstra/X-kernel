# Periodic NMI through a neighbor's timer

A common periodic NMI source. Each CPU's ordinary owned timer samples its next
CPU in a fixed ring through KIRQ's NMI IPI transport. The timer policy and source
lifecycle contain no x86 register access. Currently x86 implements the transport;
other architectures reject it until genuine nonmaskable IPI delivery is supplied.

Select `KFEAT_NMI=y` and `KFEAT_NMI_IPI=y` on x86 with `NR_CPUS >= 2` and at least
two CPUs actually booted. PMU and IPI periodic sources are mutually exclusive.
Consumers use the existing `khal::nmi::enable_periodic_nmi` interface on every
participating CPU, after local timer services initialize. The minimum period is
10 ms. Each CPU has to stop successfully before any participant restarts.

An observer must still receive ordinary timer IRQs. A stalled observer leaves
its successor unsampled; loss of all timer IRQs cannot be detected. PMU remains
the independent sampling option. CPU hotplug and partial ring removal are not
supported. The bounded multi-CPU terminal report protocol is a separate change;
x86 watchdog hardlockup integration remains gated until that protocol is ready.

Validation uses the Make/Kconfig workflow. After preparing the x86 QEMU defconfig
with the NMI options above:

```bash
make clippy
make UNITTEST=y UNITTEST_CRATE=kcpu,irq_driver,x86_apic,kirq,nmi_ipi,kipi,kplat_x86_64 \
  SMP=4 ACCEL=n NET=n VSOCK=n QEMU_ARGS=-no-reboot run
```

Source-selected x86 test boots run a hardware integration probe before ordinary
cases. It holds ordinary IRQs disabled on a peer until timer-driven NMI sampling
arrives, checks NMI-to-hardirq work handoff, and stops/restarts all participants.
`SMP=1` verifies runtime source rejection instead. The runner must supply an
external QEMU timeout for missing hardware progress. Unit tests separately drive
coalescing, registration epochs, deadlines and failure retry deterministically.

See [design.md](docs/design.md) and [security.md](docs/security.md) for lifecycle,
execution context and pending-delivery guarantees.
