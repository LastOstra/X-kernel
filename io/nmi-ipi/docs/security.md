# Security and execution contracts

This source is privileged kernel integration. Its external inputs are the period
and permanent `fn()` callback supplied by a trusted consumer. Start rejects NMI
context, periods below the 10 ms observer interval, single-CPU configurations,
unsupported transport and duplicate local registration. The owner must serialize
all local management, collect successful shutdown of all original participants
before any restart, and keep their CPU membership fixed; hotplug is not
supported.

NMI callbacks cannot block, allocate, schedule or enable ordinary IRQs. Callback
storage contains only a permanent code pointer. It is published before KIRQ
admission opens and accessed only by the target CPU. Ordinary local management
runs pinned with IRQs masked, excluding replacement over a live callback. The
function-pointer reconstruction is the only raw-code-pointer boundary in this
crate; no captured allocation is reclaimed at shutdown.

Period publication uses Release/Acquire to publish callback/deadline state to
remote observer timers and the local NMI. Deadline replacement uses compare
exchange so a delayed observer cannot overwrite a changed restart deadline. KIRQ
owns the separate epoch/pending transition and revalidates target admission.
A transport failure retains pending work and may still result in delivery. These
APIs promise submission and callback admission, not hardware cancellation or a
physical-source drain.

Observer callbacks execute in ordinary timer IRQ context outside timer locks.
They perform bounded atomic operations and one bounded irqchip send. They do not
wait for the target to execute a callback. Terminal quiescence never cancels
synchronously; normal shutdown cancels only this CPU's timer outside NMI. Timers
and callback metadata remain allocated for kernel life, including failed starts.

This source is not independent of ordinary IRQ progress. A failed observer can
leave its successor unsampled, and simultaneous loss of all timer IRQs is
undetectable. Missing delivery must not be treated as proof of a healthy CPU.
PMU is the preferred independent source where supported. Unexpected hardware
NMIs with no queued IPI request do not invoke this consumer.
