# Neighbor timer periodic NMI source

`nmi-ipi` implements `kplat::nm_irq::PeriodicNmiSourceIf` using the common owned
timer service and KIRQ's `nmi_ipi` admission/dispatch API. It owns no LAPIC, GIC,
PMU register, interrupt vector or ordinary IRQ completion cookie. The irqchip
supplies `NmiIpiTransportIf`; currently x86 provides the real transport and other
architectures explicitly reject preparation.

All present CPUs participate in a fixed successor ring. Each local start records
a consumer and sampling period, opens local NMI IPI admission, then starts a
permanent owned observer timer. Every 10 ms the timer checks its successor's
absolute deadline. A due target receives a coalesced software request followed by
an NMI doorbell. Successful submission advances the deadline from the observation
time; failed submission leaves it due for retry. There is no burst catch-up.
Period is at least 10 ms; normal sampling delay is one observation interval plus
IRQ and transport latency, with no real-time guarantee.

Source state is separate from the NMI mechanism. Native x86 vector 2 does not
promote a registered ordinary IRQ. Its KIRQ NMI entry consumes pending IPI work
without ordinary LAPIC EOI. A future architecture adapter can implement the same
transport after providing actual nonmaskable delivery; an ordinary SGI is not a
substitute. PMU and this source are mutually exclusive system selections.

Before restarting any CPU, the owner must collect successful shutdown on every
original participant. This drains all remote observer callbacks before their
registration state is reused. Start/stop/restart is coordinated outside NMI. Terminal
quiescence closes local admission, drops queued requests and disables this CPU's
observer by publishing period zero; it never waits for another CPU. Reusable
shutdown additionally cancels the local owned timer. Timer storage is retained for
kernel life and reused after restart. A delayed hardware NMI can still arrive;
closed admission prevents it from invoking the old consumer. It is not a hardware
transport drain barrier.

At least two actual CPUs are required. CPU hotplug and partial ring removal are
unsupported: stopping an observer also removes sampling of its successor. Loss
of timer IRQs on every CPU cannot be detected; PMU remains the independent
sampling option where available. This change supplies the source, not the later
bounded multi-CPU terminal reporting protocol. x86 hardlockup watchdog selection
remains disabled until that report integration is ready.

Deterministic tests drive deadlines, send failure, shutdown and replacement
without relying on QEMU timing. Hardware NMI transport and GS/IST behavior are
covered by the architecture integration tests.

With the neighbor source selected, x86 unit-test boots additionally run a hardware
integration probe before ordinary cases: every CPU arms the source, a peer holds
ordinary IRQs disabled until a timer-driven NMI samples it, and all CPUs stop and
restart the source before repeating the check. The probe restores disabled state,
has no wall-clock performance assertion, and relies on the external QEMU timeout.
A one-CPU boot checks source rejection instead. This probe is isolated from the
unit tests' deterministic state-machine assertions.

A failed observer rearm closes local source admission and emits best-effort
emergency diagnostics. It never reports an armed consumer with a silently dead
local observer timer. x86 runtime also prepares an ordinary fixed irq_work IPI
before publishing NMI capability to consumers, so NMI-side reclamation can defer
to ordinary hardirq context.
