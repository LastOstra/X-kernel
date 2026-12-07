# kworkerpool_ng — Design

## Positioning

`kworkerpool_ng` is called by `kworkqueue_ng`, which implements the two contracts this crate
defines (`ExecutionProvider`, `AcquiredExecution`) and owns everything about admission,
cancellation and flushing. `entry` links this crate so the kernel binary can establish the
services during early initialisation. No driver or filesystem depends on this crate directly;
ordinary callers reach it through the queue layer.

| This crate uses | For |
| --- | --- |
| `ktask` | worker and manager tasks, affinity, durable waits, prepared timers |
| `kspin` | the dispatcher and worker locks (`SpinNoIrq`) |
| `kirq` | effective softirq context and local notification |
| `kipi` | allocation-free remote notification for bottom-half domains |
| `intrusive-collections` | Arc-owned intrusive list membership |
| `kcompletion` | provider-detachment receipts |
| `ktime-types` | monotonic deadlines for idle retirement |
| `kcpu-id-map`, `khal` | boot-CPU identity and per-CPU time |
| `kalloc-types`, `kerrno`, `kbuild-config` | allocation flags, error type, stack size |
| `unittest` | kernel test registration |

All modules are private; the crate root re-exports the dispatcher and provider types, the
acquisition and execution traits, the task-context and bottom-half services, and their error
types.
Under `cfg(unittest)`, `test_support` adds two fixtures consumed by queue-core integration
tests: a held provider inspection and a local bottom-half service binding.

What callers need and what counts as satisfied lives in `docs/requirements.md`
(`IR-01`…`IR-08`, `AR-01`…`AR-09`, `SR-01`…`SR-11`). This document does not restate that
argument; every design decision below names the requirement it serves.

## Scope

| File | Responsibility |
| --- | --- |
| `src/lib.rs` | visibility boundary and re-exports |
| `src/dispatch.rs` | provider list membership, retained demand, claim and finish |
| `src/provider.rs` | per-provider dispatch state and detachment accounting hooks |
| `src/provider_detachment.rs` | completion receipt once inspection references retire |
| `src/execution.rs` | the two contracts between the management layer and execution |
| `src/pool.rs` | fixed worker slot table, occupancy and wake decisions |
| `src/worker.rs` | one worker slot's state and retained task reference |
| `src/task_context.rs` | task-context service set, worker acquisition, parking, prepared notification |
| `src/task_context/wake.rs` | the prepared notification handed to producers |
| `src/task_context/manager.rs` | task creation and reaping, idle retirement, deadline wake, freeze checkpoints |
| `src/task_context/runtime.rs` | per-CPU runtime join, startup and stop |
| `src/task_context/services.rs` | joined startup and stop across boot CPUs |
| `src/bottom_half.rs` | CPU and priority bound bottom-half dispatch and its pass |
| `src/bottom_half/wake.rs` | prepared bottom-half notification, local and remote |
| `src/bottom_half/services.rs` | preparation of both priorities on every boot CPU |
| `ut-tests/` | per-module service tests and the two exported fixtures |

## Architecture

Three components and one pair of contracts. The management layer never holds an execution
entity, and an execution entity never decides whether work is accepted.

```text
   producer ─┄▶ [dispatcher] ──▶ [execution entity] ──▶ [adapter callback]
                  │    ▲                 │                      │
                  │    └─────────────────┘                      │
                  ▼                     ▼                       ▼
           [provider list]         [slot table]          [occurrence cleanup]

   legend:  ──▶  handoff of a claim or of work    ┄▶  demand signal, no work runs
            ▲──  provider returned for another turn (requeue at the FIFO tail)
```

The dispatcher owns one ready queue of providers per domain per CPU and the dispatch state of
each provider; a demand signal either inserts the provider once or coalesces into the state
already recorded. An execution entity — a normal worker task or one bottom-half activation —
asks the dispatcher for at most one ready occurrence, receives a consumable value, and runs
it outside every service lock. Returning the provider to the list happens before the callback
runs, so a callback that blocks cannot hold the dispatcher or delay the next provider.

| Component | Purpose | Key interfaces | Location |
| --- | --- | --- | --- |
| contracts | the only place management and execution meet | `ExecutionProvider`, `AcquiredExecution`, `ProviderRemainder` | `execution.rs` |
| dispatcher | retain demand, order inspections, hand out one claim at a time | `ProviderDispatcher`, `ProviderRegistration`, `ProviderBinding` | `dispatch.rs`, `provider.rs`, `provider_detachment.rs` |
| task-context capacity | sleeping execution entities whose count follows demand | `TaskContextServices`, `TaskContextFreezePolicy`, `TaskContextCpuRuntimeError` | `task_context.rs`, `task_context/*`, `pool.rs`, `worker.rs` |
| non-sleeping capacity | bounded activations on the interrupt return path | `BottomHalfServices`, `BottomHalfService`, `BottomHalfPriority`, `BottomHalfPrepareError`, `BottomHalfRunError` | `bottom_half.rs`, `bottom_half/*` |

One inspection yields at most one occurrence plus a `ProviderRemainder` snapshot: `More`
retains the provider for another turn, `Empty` records that no further eligible demand was
observed at that instant. Either value can accompany an acquired execution or an empty
attempt, and concurrent signals are retained independently, so `Empty` is not a drained
queue. Occupancy of an execution entity derives only from the optional execution, never from
the remainder. The adapter prepares a provider, publishes demand, then invokes the matching
prepared waker; an acquired execution must remain valid independently of the temporary provider
reference handed back during inspection.

## Execution Context and Calling Constraints

| Action | Task | Bottom half | Hard interrupt | NMI |
| --- | --- | --- | --- | --- |
| notify (demand signal) | yes | yes | yes | no |
| claim and run on sleeping capacity | worker task only | no | no | no |
| claim and run on non-sleeping capacity | no | yes | no; the handler only notifies | no |
| register or detach a provider | yes, before the provider is notified | no | no | no |
| start or stop the service | yes, during early initialisation | no | no | no |

Allocation is confined by context: registering a provider and preparing a service allocate in
task context; after that, notify, selection, finish, detach and notification delivery allocate
nothing. A worker grows capacity only inside the manager task. Adapter and callback behaviour
is the caller's responsibility, recorded as preconditions in `docs/requirements.md`.

Early boot before the task, timer and interrupt providers are initialised is unsupported, as
are NMI and CPU hotplug. A bottom-half activation validates softirq context and the target
CPU before selecting a provider, so a hard interrupt that preempts softirq is rejected with
`BottomHalfRunError::InvalidContext` rather than executed as a bottom half. Normal callbacks
may sleep; bottom-half callbacks may not. A prepared bottom-half waker carries only the CPU
and priority: with preemption disabled, local delivery raises the softirq and remote delivery
sends a fixed inter-processor interrupt reason, and neither path allocates a closure or runs
work inline. Remote delivery additionally requires the destination interrupts to be
initialised and enabled with actions installed, so presence in the CPU map is not readiness.

## State Machines

`ProviderState` is protected together with list membership by the owning
dispatcher's `SpinNoIrq` lock. Every row is a transition, not a description.

| State | Event | Result |
| --- | --- | --- |
| Idle | notify | Queued, inserted once |
| Queued | notify | stays Queued, coalesced |
| Queued | selection | Inspecting, removed from the list |
| Inspecting | notify | InspectingNotified |
| InspectingNotified | notify | stays InspectingNotified |
| Inspecting | finish | Queued if `More`, otherwise Idle |
| InspectingNotified | finish | Queued, even when the claim was empty |
| Idle, Queued | detach | Detached, queued node removed, accounting closed once |
| Inspecting, InspectingNotified | detach | InspectingDetached, accounting closed once |
| InspectingDetached | finish | Detached, never requeued |
| Detached, InspectingDetached | notify or detach | no new demand, no second closure |

Each queued provider owns an `Arc` transferred to its inspection. Finishing returns remaining
demand to the FIFO tail before the acquired execution is consumed, and dropping an unfinished
inspection requests another turn unless the provider detached. Detachment completion is a
two-condition gate rather than a state: accounting closed, and zero outstanding inspections,
where a reference released outside the dispatch lock still counts.

`WorkerState` (`worker.rs:13`) has eight states, and `Parked` carries the idle deadline it
started from.

| From | Event | To |
| --- | --- | --- |
| Empty | manager reserves a slot | Creating |
| Creating | task entry prepared | Prepared |
| Prepared | worker task publishes itself | Available |
| Available | demand present, selection begins | Selecting |
| Selecting | claim acquired | Occupied |
| Selecting | no claim available | Available |
| Occupied | callback and cleanup finished | Available |
| Available | protected empty-demand observation | Parked, with the current monotonic time |
| Parked | wake reserved | Available |
| Parked | idle deadline or quiescent stop | Retiring |
| Retiring | task exit published, manager reference released | Empty |
| Creating, Prepared | unactivated attempt disposed | Empty |

The fixed positive slot limit counts every non-empty state, so growth reserves before it
allocates. The manager grows when no slot is reserved yet, which is the start-up baseline, or
when demand has no usable worker and a slot is available. Saturation retains provider demand
instead of refusing anything. Excess idle workers retire while one idle baseline remains, and
an occupied worker never retires. An idle deadline outside the timer range is omitted, leaving
the worker usable rather than lost.

## Critical Flows

### Start-up, complete coverage or nothing

1. `TaskContextServices::start_with_policy` validates context, boot-CPU identity and the idle
   interval before touching any state.
2. Per CPU, three fixed boxed slices are reserved: worker states, optional task wakers, and
   optional task references. Failure here drops the prepared locals with no worker slot
   admitted.
3. The state and waker tables exist before the cyclic service reference is built, and all
   three exist before the manager entry is prepared or any task is activated. The optional
   tables are initialised without cloning or allocating elements.
4. The manager closure is allocated as one prepared task entry with `KERNEL` flags after
   those checks, holding no dispatch or worker lock, and requiring the caller to hold no lock
   that reclaim, I/O or filesystem callbacks need. The task constructor consumes the entry
   without reboxing.
5. Each per-CPU runtime starts in order. A recoverable failure stops and joins the
   successful prefix, so no partial service collection is published. There is no
   implicit freeze-policy default; each service set passes `TaskContextFreezePolicy`,
   and `kworkng` currently passes `Cooperative`.
6. Bottom-half preparation creates both priorities on every boot CPU without registering
   actions, and releases all detached storage on failure. Absent boot CPUs report
   `BottomHalfPrepareError::CpuUnavailable`; transport failures stay inside notification
   delivery rather than the preparation API.

### Steady state, one sleeping worker

1. Freeze checkpoint at the top of the loop. No provider inspection, execution payload or
   worker lock survives this boundary, and a previously claimed callback has already returned.
2. Under `dispatch.with_demand` the worker takes the worker lock and reads its protected
   phase: `Retiring` returns from the task, present demand wakes the worker and begins
   selection, and otherwise an `Available` worker is parked with the current monotonic time
   while the manager is woken to reconsider idle policy.
3. Parking happens outside both locks through the prepared task wait, which retains a wake
   arriving between unlocking and sleeping. A spurious wake is not availability, so the loop
   rechecks the protected phase.
4. Selection pops one queued provider, the claim runs with no dispatch lock held and no
   callback executing, and finishing requeues according to the remainder.
5. Selection is completed under the worker lock, then the service kicks: requeued demand can
   wake another worker before this callback sleeps.
6. The callback runs, and only then is execution finished under the worker lock. A callback
   that sleeps holds this entity and nothing else.

### Idle retirement

The manager prepares one task wait and one timer, and its timer callback only wakes the
manager. A park notification reschedules the idle policy; retiring tasks use a positive exit
recheck at one millisecond. A quiet baseline needs no periodic timer, and repeated passes
without a deadline avoid acquiring the timer owner lock. A manager-local flag records a
cancellation obligation after a successful timer start; when no deadline is needed,
synchronous cancellation runs only if that obligation exists and then clears it. Timer expiry
does not clear the flag, and the final timer drop still drains delivery unconditionally.
Published task exit permits slot reuse; it does not assert that the upstream deferred
finaliser has already released the task stack.

### Non-sleeping activation

A pass validates softirq context and the CPU it was prepared for, then runs at most the
configured number of provider turns and returns whether the provider list is still non-empty
afterwards. A turn counts a provider inspection, including an empty claim, so the budget bounds
empty scans as well as work. A callback runs inside its turn and never spans a turn boundary.
Remaining demand requests another activation through the prepared waker, and a producer that
races an empty exit supplies its own notification. The provider serialises passes, and the
softirq runner keeps preemption protection across the action, so the pass needs no additional
guard to keep the validated CPU stable. Panics from the adapter, callback, cleanup or waker
propagate; there is no recovery and no implicit completion of an abandoned claim.

### Stop, joined and repeatable

Producers stop, acquired executions drain, providers detach and their receipts are awaited
before `TaskContextServices::stop`. Stop joins managers and workers, drains manager timers, and may
be called repeatedly. Calling it from an owned worker or manager task is rejected by the
context check before any stop effect. Dropping the service collection does not stop live
tasks, so an explicit joined stop is required, and bottom-half owners must outlive all
producers and active passes. A whole-provider teardown request survives manager start-up and
does not stop a single queue.

## Concurrency Model

Two locks, both `SpinNoIrq`, and one order that is never reversed: **dispatch → workers**, or
**dispatch → provider completion**. A worker reads the demand flag through the dispatcher and
only then takes the worker lock (`task_context.rs:224-243`); nothing takes the worker lock and then
reaches for the dispatcher.

| Phase | Locks held | Allocation | Callback may run |
| --- | --- | --- | --- |
| notify | dispatch | none | no |
| selection, which pops one queued provider | dispatch | none | no |
| claim | none | none | no |
| finish, which requeues | dispatch | none | no |
| callback and payload cleanup | none | adapter's choice | yes |
| park or wake of a worker | workers, then none across the sleep | none | no |
| provider detach and receipt | dispatch, then provider completion | none after preparation | no |

The only atomic in the crate is the intrusive list link (`AtomicLink`, `dispatch.rs:58`).
Membership is mutated exclusively under the dispatch lock; the link is atomic because the
intrusive list API requires it, not because insertions race. Every state transition in the
table above therefore happens with the state and the list membership protected by one critical
section, which is what makes the coalescing state a safe merge point rather than a race
window.

Two hazards are handled explicitly. A wake arriving between unlocking and sleeping is retained
by the prepared task wait, so a parked worker cannot lose a notification, and a spurious wake
is not treated as availability because the loop rechecks the protected phase before selecting.
Reentrancy is refused at the boundary rather than reasoned about: a worker asserts the CPU it
was created for (`task_context.rs:205`), and a bottom-half pass rejects a hard interrupt that
preempts softirq instead of running it as a bottom half.

Hot-path costs follow from one choice: the worker slot table is fixed and positive, so a
producer's notify neither allocates nor scans, at the cost of a worker scan bounded by the
configured slot count and cold idle maintenance that can be quadratic in that count.
Saturation retains provider demand instead of refusing a submission.

Unsafe code in this crate is concentrated in the dispatcher: four accesses of a provider's
state through its `UnsafeCell` under the dispatch lock, one cursor built from an `Arc`
pointer, and one `unsafe impl Sync` for the provider type. Two further blocks exist outside the
dispatcher, in the normal service's initialised-storage read and in the manager's timer start.
The invariant each relies on, and the evidence that discharges it, are recorded in
`docs/security.md`.

## Resource Lifecycle

A provider is registered once and owned by the dispatcher as an `Arc`. The provider carries a
`Weak` back-reference to its dispatcher (`dispatch.rs:57,112`) and every entry point first
compares that identity against the receiver (`dispatch.rs:138`), which both rejects a foreign
provider and prevents a strong reference cycle. When a provider is selected, the queued `Arc`
transfers to the inspection; finishing returns remaining demand to the FIFO tail before the
acquired execution is consumed, and dropping an unfinished inspection requests another turn
unless the provider has detached.

Detachment closes accounting once and completes its receipt when two conditions hold: the
accounting is closed, and no inspection reference is outstanding, where a reference being
released outside the dispatch lock still counts. The receipt is a permanent completion that is
published under the lock, then an owning deferred wake is taken and tasks are woken after
unlocking. Callers wait through the allocation-free completion-wait adapter, with no poll
registration, and must never complete or reset the receipt themselves. Detachment does not
wait for acquired executions or publisher-held references, so queue shutdown has to drain
accepted work separately. Provider controls and receipt references still allocate at setup.

Worker capacity is owned in three parts to keep the graph acyclic: the manager task
exclusively owns worker task references, the service owns the capacity table and the weak-task
wakers (`task_context/wake.rs:15-17`), and a worker closure retains the service rather than manager
ownership. Each CPU reserves three fixed boxed slices — worker states, optional wakers,
optional task references — which replace only the final boxed-slice owners, not general vector
storage. A failure drops the prepared locals before any slot is admitted, and a layout
overflow is reported as an invalid-input allocation rather than mislabelled as allocator
exhaustion.

Retirement has two paths that are not interchangeable. The idle policy retires a parked
worker only while another idle worker remains, so the service never reaches zero capacity on
its own; the whole-service teardown path retires without that condition, and queue shutdown
must not use it, because a queue that stopped by detaching would otherwise lose the capacity
its remaining providers still need.

Published task exit permits slot reuse. It does not assert that the upstream deferred
finaliser has already released the task stack, which is the task layer's contract to make, not
this crate's. Dropping a service collection does not stop live tasks: an explicit joined stop
is required, and bottom-half owners must outlive all producers and active passes. Work payload
destruction happens outside every service lock, so a destructor that re-enters the dispatcher
cannot deadlock.

## Design Decisions

Dates are the commits in which the decision landed, not the date this document was written.

### D-01 Fixed per-CPU worker slot table, reserved before task allocation
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-08` requires capacity to grow toward a ceiling without ever refusing a
  submission, and `SR-03` requires the demand signal to allocate nothing. Both fail if growth
  can allocate on the producer's path.
- Decision: We will pre-reserve a fixed positive number of worker slots per CPU, count every
  non-empty state against the limit, and reserve a `Creating` slot before any task allocation.
- Alternatives considered: A dynamically grown worker set - Bad because the producer side
  would allocate in whatever context submitted the work, and migrating a worker in progress
  would need both reservation rollback and a retry protocol that could strand retained demand.
  One kernel task per work item - Bad because the task count becomes unbounded and locality is
  lost.
- Consequences: Good: notify neither allocates nor scans, and admission is O(1). Bad:
  saturation is absorbed as retained provider demand rather than relieved by growth, a worker
  scan is bounded by the slot count, and cold idle maintenance can be quadratic in it. The
  reference count, stack and task-wait allocations on the growth path stay infallible.
- Confirmation: `pool_unittest.rs::check_capacity`,
  `manager_creates_for_retained_demand_and_respects_capacity`,
  `normal_growth_notification_does_not_spin_when_capacity_is_full`,
  `growth_predicate_distinguishes_startup_selection_and_occupation`

### D-02 Coalescing dispatch state instead of requeueing during inspection
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-03` requires the signal to be allocation-free and `SR-06` requires work left at
  a bound to be retained. A signal arriving while a provider is being inspected must neither
  insert a second list node nor be dropped.
- Decision: We will record the signal in the provider's own state under the dispatch lock and
  requeue unconditionally at finish, even when the claim was empty.
- Alternatives considered: Requeue immediately on notify - Bad because it breaks FIFO rotation
  and lets one provider starve the others. A per-worker event flag - Bad because it doubles the
  state that has to stay consistent and needs a second lock.
- Consequences: Good: one list node per provider, and an empty claim with a pending signal still
  produces a turn. Bad: `ProviderRemainder::Empty` can no longer be read as "the queue is
  drained", which is stated in `Architecture`.
- Confirmation: `notifications_coalesce_into_one_owned_list_node`,
  `duplicate_notifications_request_only_one_list_insertion`,
  `notification_during_empty_inspection_is_not_discarded`,
  `either_order_of_notification_and_empty_finish_retains_demand_once`,
  `bounded_legal_event_sequences_match_retained_demand_model`

### D-03 Bound the activation in turns, and count empty turns
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-05`, `SR-06` and `AR-05` bound an activation rather than an item, because an
  item's duration belongs to the caller.
- Decision: We will run at most the configured number of provider turns per activation, count a
  turn even when the claim is empty, and request another activation while the provider list
  remains non-empty.
- Alternatives considered: A time-based bound - Bad because enforcing it would mean interrupting
  a running callback whose stack this crate does not own. An unbounded drain - Bad because one
  long provider then monopolises the path every device on that CPU shares.
- Consequences: Good: the shared path has a per-activation ceiling that holds even when many
  providers are empty. Bad: a burst of empty providers consumes budget without executing anything,
  which is the price of bounding scans rather than work.
- Confirmation: `bounded_pass_stops_on_empty_list_and_counts_empty_demand`,
  `bounded_pass_preserves_rotation_across_budget_exits`,
  `empty_turn_exhausts_budget_without_consuming_next_callback`,
  `retained_empty_demand_does_not_make_a_single_turn_loop`

### D-04 Two independently budgeted non-sleeping priorities
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-07` requires urgent work to be reached without waiting on a bulk backlog, and
  `AR-06` records why ordering inside one domain is insufficient.
- Decision: We will prepare both priorities on every boot CPU as separate services, each with
  its own dispatcher, provider list and turn budget, while the integrator owns vector
  registration. Normal priority maps to the tasklet level and high priority to the interrupt
  level.
- Alternatives considered: One domain with ordering by importance - Bad because a queue position
  still lets a burst in the lower priority consume the whole turn budget of one activation.
- Consequences: Good: the two domains cannot spend each other's turn budget. Bad: twice the
  prepared state per CPU, and an integrator that registers only one vector silently loses the
  other domain's coverage.
- Confirmation: `prepared_bh_services_cover_both_priorities_on_every_cpu`,
  `prepared_bh_service_reports_public_cpu_error`

### D-05 Weak owner identity checked at every entry point
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-04` requires one handoff per occurrence. A provider handed to the wrong dispatcher
  would let two dispatchers claim the same occurrence.
- Decision: We will store a `Weak` back-reference to the owning dispatcher in each provider and
  compare its pointer identity before any operation on the provider.
- Alternatives considered: A strong reference back to the dispatcher - Bad because it forms a
  cycle and queued providers would never be released. A global handle table - Bad because it
  allocates on notify and introduces an identifier space of its own.
- Consequences: Good: no cycle, no allocation, and a foreign provider panics instead of corrupting
  a list. Bad: the check is a panic, so a mismatch is a programming error rather than a
  recoverable outcome.
- Confirmation: `dropping_private_dispatcher_releases_queued_nodes_without_a_cycle`. The
  foreign-provider rejection itself has no test: it is the assertion at `dispatch.rs:138`,
  covered by review only.

### D-06 Detachment receipt as a permanent completion, woken after unlock
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-12` requires removing a provider to reach a point where no in-progress
  inspection can still reach it, without waiting for a callback, and `AR-10` fixes the
  boundary of that promise to inspection reachability only.
- Decision: We will count outstanding inspections including references released outside the
  dispatch lock, publish completion under the lock, take an owning deferred wake, and wake
  tasks after unlocking.
- Alternatives considered: Poll registration per waiter - Bad because it allocates per waiter
  and adds a second lifetime to manage. Waiting under the dispatch lock - Bad because the
  callback path takes that lock, so it deadlocks.
- Consequences: Good: one permanent completion state, no re-registration, and late notices
  cannot reopen a detached provider. Bad: the receipt does not cover acquired executions or
  publisher-held references, so the caller still has to drain accepted work.
- Confirmation: `detach_waits_for_inspection_and_ignores_backlog_notices_and_drop_retry`,
  `detachment_wakes_after_unlock_exactly_once_in_both_finish_orders`,
  `detach_after_state_finish_still_waits_for_reference_retirement`,
  `detach_from_every_live_state_is_terminal`,
  `idle_detach_receipt_is_durable_and_late_notices_do_not_reopen_source`,
  `detach_interleavings_match_independent_model`

### D-07 Fixed boxed slices and joined rollback at start-up
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-02` and `AR-02` require all-or-nothing coverage, because a service present on
  only some CPUs produces work that is accepted and never executed.
- Decision: We will reserve three fixed boxed slices per CPU, build the state and waker tables
  before the cyclic service reference, prepare the manager entry as a fallible allocation, and
  on failure stop and join the already-started prefix.
- Alternatives considered: Lazily boxed per-worker storage - Bad because it moves allocation
  into the growth path that runs under demand pressure. Publish a partial service with a
  per-CPU status report - Bad because an early submitter never reads the report and cannot
  distinguish "not running" from "slow".
- Consequences: Good: a failure returns before activation, notification installation or worker
  reservation, and no partial collection is published. Bad: per-CPU memory is committed at
  start-up rather than on first use, and a layout overflow must be reported as an invalid-input
  allocation rather than allocator exhaustion.
- Confirmation: `fixed_waker_slots_start_empty_and_release_installed_owners`,
  `fixed_capacity_overflow_rejects_before_entry_preparation`,
  `normal_services_join_started_prefix_on_entry_no_memory`,
  `normal_services_cover_boot_cpus_and_join_all`,
  `normal_runtime_waits_for_baseline_and_joins_on_stop`

### D-08 Opt-in cooperative freeze policy, fixed before publication
- Status: accepted
- Date: 2026-11-12 (`28c7f6354`, !1341)
- Context: `SR-11` and `AR-09` require a pause to be reported only when no occurrence is in
  progress, which is observable only at a boundary between turns.
- Decision: We will fix the freeze policy for the whole prepared service set before manager or
  worker publication, check the freeze point at the top of the worker loop outside both locks,
  and park idle cooperative workers through the freezable prepared wait.
- Alternatives considered: A mutable queue-level switch - Bad because a policy that changes at
  runtime cannot be reasoned about at a checkpoint. Inferring the policy from service names -
  Bad because it changes behaviour silently.
- Consequences: Good: `KeepRunning` services keep ordinary parking and shared kernel defaults
  are unchanged, and a cooperative worker never acknowledges a freeze mid-selection or
  mid-callback. Bad: only dedicated providers qualify, so a callback that needs other frozen tasks
  to finish makes the coordinator time out, and power-management, RTC and recovery work must use
  separate service sets. The cooperative manager retains its timer and worker references while
  frozen, and stop or join must occur after thaw.
- Confirmation: `cooperative_idle_worker_freezes_without_work_and_defers_new_demand_until_thaw`,
  `cooperative_manager_freezes_idle_and_defers_stop_until_thaw`,
  `smp_cooperative_workers_hold_work_on_distinct_cpus_and_resume_each_round`

### D-09 Prepared task wait instead of a flag-and-sleep handshake
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `SR-06` requires no accepted occurrence to be stranded and `AR-03` requires the
  signal to be cheap. A wake landing between unlocking and sleeping would strand it.
- Decision: We will prepare the task wait before publishing the waker, so a wake arriving in
  that window is retained and delivered, and recheck the protected phase after every wake.
- Alternatives considered: Sleeping on a flag with interrupts disabled - Bad because the
  callback may sleep, so that context is unavailable. Polling - Bad because it burns the CPU
  the bound in `D-03` exists to protect.
- Consequences: Good: no lost wakeup and no spurious-wake loop. Bad: every worker carries a
  prepared wait object for its lifetime, and the notification path must resolve a waker that
  can outlive a quiescent service.
- Confirmation: `normal_worker_wake_before_actual_park_is_not_lost`,
  `normal_worker_rechecks_after_spurious_wake`,
  `normal_prepared_notification_wakes_remote_worker_with_irqs_masked`,
  `normal_notification_can_outlive_quiescent_service`

### D-10 Ownership split that keeps the reference graph acyclic
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: `AR-08` requires idle capacity to be released, which is impossible if a worker
  closure holds a strong reference to the manager that reaps it.
- Decision: We will let the manager task exclusively own worker task references, the service own
  the capacity table and the weak-task wakers, and a worker closure retain the service only.
- Alternatives considered: Workers holding the manager - Bad because retirement could not release
  the manager while any worker was alive. A single owner for both - Bad because the manager task's
  lifetime and the service's lifetime differ, and stop has to join one without dropping the
  other.
- Consequences: Good: retirement and stop are both possible, and dropping the dispatcher releases
  queued nodes without a cycle. Bad: ownership spans three objects, so a change to any one of
  them must be checked against the other two.
- Confirmation: `normal_worker_retained_demand_progresses_while_callback_sleeps`,
  `distinct_capacity_owners_are_independent`,
  `borrowed_execution_survives_source_retirement_while_external_owner_lives`

### D-11 Test fixtures hold erased callbacks in nowait-allocated owners
- Status: accepted
- Date: 2026-09-25 (`1532f845c`, !856)
- Context: test-only, so it serves no requirement id. The contract fixtures must observe
  destruction before return and exactly-once cleanup after a provider's final release, without
  changing production ownership.
- Decision: We will keep erased provider and execution callbacks in boxed owners allocated with the
  nowait flag, consume the execution wrapper when it calls its mutable callback, and take the
  drop probe from an option inside the callback.
- Alternatives considered: Allocating fixtures with the reclaim-safe flag - Bad because the
  fixture would exercise a different allocation path from the one under test. Recording the
  probe outside the callback - Bad because it cannot prove destruction happened before return.
- Consequences: Good: fixture allocations remain fatal on failure and production provider ownership
  and worker admission are untouched. Bad: this constrains test code only, and does not make
  nested allocations, task preparation or later callbacks safe in atomic context.
- Confirmation: `execution_unittest.rs`, and the two fixtures exported by
  `ut-tests/test_support.rs`

## Limitations

Each entry states why this design cannot offer the property. The caller-facing non-promises
are in `docs/requirements.md` and are not repeated here.

| Not offered | Why this design cannot offer it |
| --- | --- |
| Bounded callback latency | A callback runs inside its own turn to completion, so bounding it would mean unwinding a stack this crate does not own |
| Forced termination of a callback | Same reason, and there is no landing pad around caller code |
| Panic recovery | Panics from the adapter, callback, cleanup and waker propagate across the contract boundary by design |
| Progress under memory reclaim | Growth allocates in manager task context and no rescuer entity exists |
| Cross-CPU balancing | A worker asserts the CPU it was created for, so no stealing path exists to move work |
| Coverage of a CPU appearing after start-up | Services are prepared against the boot-CPU map and joined at start-up by `D-07` |
| Constant-time idle maintenance | Retirement scans the fixed slot table, which `D-01` fixes deliberately |

What the local suite establishes is equally bounded: it covers dispatch state conservation,
coalescing, reference retirement, reentrant destruction, capacity accounting, real worker
growth, parking and retirement, start-up rollback, bottom-half preparation and the cooperative
freeze rounds. The freeze tests keep all CPUs online, so they establish task cooperation only -
they do not establish platform suspend, do not cover queue semantics, which belong to the
management layer's integration tests, and do not exercise hotplug, which is out of scope.

## Revision History

| Date | Change | Reviewer |
| --- | --- | --- |
| 2026-09-25 | Initial services: dispatcher, normal capacity and bottom-half capacity (`1532f845c`, !856) | — |
| 2026-11-12 | Cooperative freeze policy added (`28c7f6354`, !1341) | — |
| 2026-12-03 | Restructured to the four-lane standard. The two change-log sections that opened this file became `D-07` and `D-11`; motivation moved to `docs/requirements.md`; caller-facing non-promises moved to its `Limitations` and `Non-Goals`; the stage note about the legacy workqueue was dropped as process state; every claim about a lock, a state or a drop path was re-checked against the provider, which corrected two overstatements - the deferred task-stack release belongs to the task layer, and the intrusive link's atomicity is a library requirement rather than a lock-free handoff | — |
| 2026-12-03 | Reconciled with `docs/requirements.md` 1.1: `D-06` cites `SR-12` instead of a stop precondition, `Resource Lifecycle` records that the idle policy keeps one idle entity while whole-service teardown deliberately bypasses it, and "turn allowance" was renamed to "turn budget" to stop colliding with the queue layer's in-progress limit. | WeiKang Guo |
