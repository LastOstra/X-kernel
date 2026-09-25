# Prepared Workqueue API

## Purpose And Scope

`kworkng` provides service initialization, default queue selectors, independent
queues and safe ownership wrappers above `kworkqueue_ng` and `kworkerpool_ng`.
Prepared submission reuses stable storage, avoiding per-submission allocation
from task, BH and hard IRQ context. NMI is unsupported. Preparation and
synchronous waits require sleepable task context.

This crate does not activate itself. Production startup and network callers
continue using their existing implementation until the integrator explicitly
switches them. No experimental selection Kconfig, GC extension, benchmark startup
or legacy removal is included here.

Scope: `services.rs`, `defaults.rs`, `queue.rs`, `normal_queue.rs`, `owned.rs`,
`work_handle.rs` and `delayed_work_handle.rs`. Queue state, timer transfer, color
accounting and execution scheduling belong to the two subordinate crates.

## Architecture

```text
runtime::init
  -> Services: NormalServices + BottomHalfServices + three default Queues
  -> atomic Tasklet/High action registration
  -> SERVICES publication under registry lock

DefaultQueue ----------------> submission only; no default shutdown authority
create_queue ----------------> Arc<WorkQueue>: independent flush/close authority
NormalQueue -----------------> normal-task-only queue authority
WorkHandle / DelayedWorkHandle
  -> Arc<Owner<W>>: shared closure gate + retained default reclamation queue
     -> Arc<Storage<W>>: pinned W + prepared one-shot reclamation Work
```

`Work`, `DelayedWork` and configuration/error types are re-exported without a
second management model. `DefaultQueue` does not expose its underlying Queue.
`NormalQueue` cannot be constructed from an arbitrary BH queue. Safe static and
owned callbacks therefore run only in normal tasks, never inline or in BH context.
Borrowed publication and all BH publication retain the core unsafe contract.

## Dependencies

- `kworkqueue_ng`: configuration, borrowed Work, delayed timer lifecycle, queue
  admission/drain, optional diagnostic directory and terminal retirement hook.
- `kworkerpool_ng`: prepared per-CPU normal/BH execution services.
- `kirq`: group action registration and CPU-pinned softirq invocation.
- `ktask`, `khal`, `kcpu_id_map`, `ktime_types`: context checks, CPU identity,
  boot map, scheduling and time; real task/timer fixtures also use these providers.
- `kspin`: IRQ-compatible registry and handle closure gates.
- `kbuild_config`: independent default normal/BH release limits; neither starts services.
- Optional `watchdog`/`kiface`: task-context warning contract, provided by this
  crate when `stall-check` is enabled. The watchdog loop is not changed here.
- `log` and `unittest`: diagnostics and kernel test registration.

## Initialization And Failure

Call `runtime::init` after every boot CPU has scheduler, timer and softirq support,
in sleepable context before exposing producers. CPU hotplug and production
unregistration are unsupported. Legacy Tasklet/High actions must not already be
installed when selecting this implementation.

Preparation validates all default configurations before starting workers, prepares
BH services, starts normal managers and binds all three default queues. A candidate
is private until installation. Under `SERVICES`, installation rejects an existing
service set or places the candidate and registers both BH actions atomically.
Readers cannot see the candidate until the registry lock is released. A conflicting
action leaves both slots unchanged and removes the candidate before release.
Rollback joins unpublished normal workers outside the registry lock.

`kirq::open_softirqs` validates length, duplicate vectors and occupied slots under
one action-table lock before writing anything. It neither invokes callbacks nor
changes pending bits. Dispatch releases that table lock before invoking the action,
so the action may safely take `SERVICES`. The softirq runner already pins the CPU;
the action does not add another preemption guard.

Successful services live for the kernel lifetime. Duplicate initialization fails
without replacing them. Allocation failure follows kernel allocator policy.
`runtime` also re-exports the provider error types carried by `InitError`, so
integrators can match startup failures without importing the provider crate.

## Public Lifetime Choices

| Choice | Storage responsibility | Execution context | Teardown |
| --- | --- | --- | --- |
| Borrowed pinned Work/DelayedWork | External caller | Normal or BH | Stop/join producers and API calls, then synchronized ordinary/physical drain |
| Static Work | Kernel-lifetime shared reference | Normal only | No storage release; still obey callback dependency rules |
| WorkHandle | Shared Owner and stable Storage | Normal only | Explicit shutdown closes all clones; final Drop schedules reclamation |
| DelayedWorkHandle | Same Owner plus prepared timer in W | Normal only | Shutdown/reclamation drains Work and physical timer delivery |

Preparation may allocate. Handle clone, prepared submission, modification and
nonwaiting cancellation do not allocate. Synchronous waits may prepare receipts
and park. Final handle release queues its already prepared reclamation Work; it
does not synchronously wait or invoke capture destructors in the caller's context.
It may revoke pending work and does not promise callback execution.

## Ownership And Closure

All clones share `Owner::is_closed`. Submission holds that IRQ-safe gate until the
underlying admission returns. Shutdown validates sleepability, permanently closes
the gate and releases it before draining W. Thus no pre-closure submitter can
publish after drain begins. Other drain errors leave the gate closed for retry;
invalid context leaves it open. Nonclosing cancel/flush retain the core's scoped
semantics and do not prevent later submissions.

The final Owner destructor transfers exactly one strong Storage reference as a
raw Arc into its private one-shot reclamation Work. Its own Storage reference also
survives until publication returns, including when remote retirement wins the race.
After that Work retires, the terminal hook reconstructs the transferred Arc, drains
W, then destroys W in place. The last allocation release may occur on the publishing
CPU, but business captures are destroyed in the normal reclamation task.

The `UnsafeCell<ManuallyDrop<W>>` allows this field's final destruction while a
publisher still borrows the separate reclamation field. No mutable W access or
reclamation Work address is exported. The terminal action is outside queue flush
accounting: flushing the default queue is not a reclamation-completion API.

Forgotten handles and strong callback/handle cycles can leak, but cannot release
storage early. Shutdown is not a promise that captures are already destroyed;
remaining handles retain them until final release. Progress requires callbacks to
return and normal providers to remain available. No panic/unwind recovery exists.

## Queue Shutdown And Delayed Work

Private queue closure drains ordinary accepted work and source inspections but
does not stop shared services or other queues. Before closure, callers must stop
producers and drain every delayed object, including timer-only arrangements.
`DelayedWorkHandle::shutdown` provides that drain for owned objects. Dropping an
Arc<WorkQueue> or NormalQueue is not implicit synchronous shutdown.

## Optional Diagnostics

`self-wait-check` forwards core callback-identity checks. It does not diagnose
arbitrary dependency cycles or destructor-originated waits. `stall-check` attaches
named records before queue exposure and implements `watchdog::WorkqueueStallCheck`.
Inspection tries the registry lock, then delegates to the core directory outside
the spinlock. Busy/unready services can be skipped; output is warning-only.
There is no reporting deadline, automatic recovery or GC work. Scheduling the
inspection belongs to the later system integration.

## Validation

Serial kernel tests temporarily install services and restore legacy BH actions.
They cover readiness rejection, atomic action registration, rollback, every boot
CPU/category, independent queue closure, static publication, shared handle closure,
racing producers/retiming, last release in IRQ-masked context and from the callback,
and delayed capture destruction after timer/callback drain. Scoped service teardown
joins normal workers so terminal reclamation tails finish before the next fixture.
These fixtures do not establish acceptance of a production startup switch.
