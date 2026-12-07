# kworkerpool_ng — Security Analysis

## Document Control

| Field | Value |
| --- | --- |
| Date | 2026-12-03 |
| Type | Re-assessment against the four-lane standard. The earlier revision covered the same crate under different section names; nothing in its conclusions was withdrawn, and two additions came from this pass (`T-14`, `T-16`) |
| Trigger | Restructuring of `docs/requirements.md` to 1.1 and `docs/design.md` to the canonical sections, which changed the identifiers this analysis refers to (`SR-nn`, `D-nn`) |
| Overall risk | Contained. Every unsafe site is guarded by one lock plus an identity check, and the crate takes no external input, so the residual risk concentrates in two places: obligations this crate cannot enforce because they belong to caller code (`T-04`, `T-14`), and the absence of a negative test for the identity check (`T-02`) |

## Scope and Trust Boundaries

The analysis covers the whole crate, including its kernel tests; no module is excluded. All
public interfaces are kernel implementation contracts intended for the queue-management layer.

Boundaries are named by where control changes hands, not by directory.

| ID | Boundary | What crosses it |
| --- | --- | --- |
| B-01 | trusted kernel caller → this crate's API | CPU ids, capacity limits, idle intervals, provider payloads, and the request to notify, detach, start or stop |
| B-02 | this crate → management-adapter code | `acquire` and `run` are caller-supplied implementations executed inside this crate's worker and bottom-half loops |
| B-03 | interrupt system → a non-sleeping activation | `kirq` delivers a softirq action and `kipi` delivers a remote notification that enters `run_pass` |
| B-04 | boot metadata → preparation | the immutable boot-CPU map from `kcpu-id-map` and identity/time from `khal` decide which CPUs get a service |
| B-05 | task and timer layer → capacity state | published task exit, prepared wakes, and timer delivery are observed by the manager as facts about worker slots |

This crate trusts `kspin` for locking and CPU pinning, `intrusive-collections` for list
ownership, `kcompletion` for the detachment receipt, and `ktask` for task creation, affinity,
exit publication, durable waits and prepared timers. It trusts `kirq` to report effective
softirq context correctly and `kipi` to deliver a notification without allocating, sleeping
or running business code inline.

Those trusts carry obligations on the other side, which are the caller and integrator
preconditions in `docs/requirements.md`: system integration must initialize the providers,
install and retain the interrupt actions, and serialize bottom-half passes; a management
adapter must keep an acquired execution valid independently of the temporary inspection
reference it was handed.

## Protected Assets

| ID | Asset | Loss means |
| --- | --- | --- |
| A-01 | one provider's dispatch state, list links and owner identity (`dispatch.rs`) | two workers inspecting one provider, or a demand signal that vanishes |
| A-02 | the dispatcher ready-provider list (`ProviderDispatcher::ready_providers`) | corruption of the FIFO that bounds fairness between providers |
| A-03 | detachment accounting and its completion receipt (`provider_detachment.rs`) | teardown frees structures an inspection still reaches, or a receipt that can be reset |
| A-04 | worker slot table, wakers and stop flag (`pool.rs`, `worker.rs`) | capacity double-assigned, or a wake lost with the only reference to a parked task |
| A-05 | manager-owned task references (`task_context/manager.rs`) | a task leaked, or a slot reused while its task is still running |
| A-06 | service coverage across boot CPUs (`task_context/services.rs`) | an accepted occurrence that no entity will ever run |
| A-07 | prepared bottom-half CPU and priority coverage (`bottom_half/services.rs`) | a domain that is accepted demand for but never entered |
| A-08 | manager timer and prepared task waits | retirement that never fires, or a wake withdrawn while still needed |

## Attack Surface Inventory

No public entry point takes a raw pointer, a user address, a device-supplied buffer, or
network or filesystem data, so the entry-point surface is entirely a kernel-caller surface.

| Entry point | Boundary | Why it is on the list |
| --- | --- | --- |
| `ProviderDispatcher::new`, `register_provider`, `notify`, `detach`, `detachment_completion` | B-01 | caller chooses the payload type and the provider lifetime; `notify` runs in interrupt context |
| `ProviderDispatcher::begin_inspection`, `run_one_turn`, `run_bounded_pass` | B-01 | these enter caller code, so they are the point where B-02 is crossed |
| `TaskContextServices::start_with_policy`, `stop`, `bind_provider`, `binding`, `service` | B-01, B-04 | caller supplies limit, idle interval and freeze policy; preparation reads the boot-CPU map |
| `BottomHalfServices::prepare`, `BottomHalfService::run_pass`, `bind_provider`, `dispatch`, `notification_waker` | B-01, B-03 | an interrupt entry executes this crate's selection and a caller's callback |
| `ExecutionProvider::acquire`, `AcquiredExecution::run` | B-02 | implemented outside this crate and run inside its loops; see `T-04` and `T-14` |
| `unsafe impl<S: Send + Sync> Sync for ProviderRegistration<S>` | B-01 | unsafety exported to every crate that shares a provider across threads; see `T-13` |

## Unsafe Inventory

The crate contains one `unsafe impl` and seven unsafe blocks. All of them are guarded by the
invariants below. `# Safety` in rustdoc is the contract published to callers; `// SAFETY:` at
each block is this crate discharging it.

| ID | Invariant |
| --- | --- |
| I-01 | Mutable access to a provider's dispatch state happens only while that dispatcher's own `SpinNoIrq` ready-queue lock is held |
| I-02 | Before any such access, the provider's `Weak` owner identity has been compared with the receiver, so the lock held is the lock that guards that provider |
| I-03 | A node reached by pointer was taken from that same list under that same lock, and the owning `Arc` keeps the allocation and its provenance alive for as long as the cursor exists |
| I-04 | No reference derived from an `UnsafeCell` escapes the critical section that produced it |
| I-05 | The payload is only shared, never mutated, through a shared reference, which is what `S: Send + Sync` buys |
| I-06 | Every reserved storage element is written before it is treated as initialised |
| I-07 | A timer is started only from the CPU-bound manager task that owns it, with an IRQ-safe handler that only wakes a prepared task and holds no service lock |

| Site | Operation | Invariant | Enforcement |
| --- | --- | --- | --- |
| `src/dispatch.rs`, `unsafe impl Sync for ProviderRegistration<S>` | declares the provider safe to share | I-01, I-02, I-05 | the `// SAFETY:` comment above the impl enumerates all four conditions; state and links are private to the module, so no caller can reach them without going through the locking methods |
| `src/dispatch.rs`, `notify` | mutable state access, then one list insertion under the same lock | I-01, I-02, I-04 | `assert_owns` runs first; the borrowed state is used inside a single `if` and not returned |
| `src/dispatch.rs`, `detach` | cursor from `Arc::as_ptr`, and mutable state access | I-01, I-02, I-03, I-04 | identity check precedes both; membership in the protected `Queued` state is what proves the pointer is a node of this list; `Arc` ownership retains the node |
| `src/dispatch.rs`, `begin_inspection` | mutable state access on a node just removed by the same locked section | I-01, I-02, I-04 | removal and access share one critical section, and the inspection holds the `Arc` it took out |
| `src/dispatch.rs`, `finish_inspection` on the return path | mutable state access under the original dispatch lock | I-01, I-02, I-04 | the inspection borrows the dispatcher and the provider `Arc` retains the allocation until the borrow ends |
| `src/task_context.rs`, the empty-slot initializer | `assume_init` on a boxed slice of optional slots | I-06 | every element is written with an empty value before the transfer, no callback runs, and no fallible step follows the reservation |
| `src/task_context/manager.rs`, timer start in the retirement path | starting a prepared timer | I-07 | the manager task is CPU-bound and sleepable, the timer is owned by it, and the handler only wakes a prepared task; the `// SAFETY:` comment at the block states the same |

The intrusive adapter comes from the library's own macro, so the field-offset and list
machinery is the vendored `intrusive-collections` implementation rather than hand-written
pointer arithmetic. No hand-written ownership reconstruction exists in this crate, and the
test fixtures add no further unsafe boundary of their own: they drive the production entries
through the safe API.

## Threat Register

**T-01 — A demand signal is lost between an empty inspection and a park**
- Threat event: A producer notifies while a worker is mid-inspection or between unlocking and sleeping, causing accepted demand to sit unattended.
- Asset: A-01, A-04
- Threat provider: trusted-kernel-caller
- Trigger: notify arriving during an inspection whose claim came back empty, or after the protected phase was read but before the task blocked
- Impact: High — stalled work with no error anywhere
- Likelihood: n/a (enforced by invariant I-01 plus the park handshake)
- Mitigation: the coalescing dispatch state records a signal that arrives mid-inspection and forces a further turn even when the claim was empty; the prepared task wait retains a wake that lands in the park window
- Verification: `notifications_coalesce_into_one_owned_list_node`, `notification_during_empty_inspection_is_not_discarded`, `either_order_of_notification_and_empty_finish_retains_demand_once`, `normal_worker_wake_before_actual_park_is_not_lost`, `normal_worker_rechecks_after_spurious_wake`
- Status: Mitigated

**T-02 — A provider belonging to another dispatcher is handed to this one**
- Threat event: A caller passes a provider created by a different dispatcher, causing two lists to mutate one node.
- Asset: A-01, A-02
- Threat provider: trusted-kernel-caller
- Trigger: a provider reference captured and passed to the wrong partition's dispatch
- Impact: Critical — memory corruption of the intrusive list
- Likelihood: n/a (enforced by invariant I-02)
- Mitigation: the `Weak` owner identity is compared before any state or list access, and an internal state or count contradiction panics rather than continuing
- Verification: review-only: module owner, 2026-12-03, because the kernel test harness documents `#[def_test(should_panic)]` as not fully supported under no_std (`util/macros/src/lib.rs:169`), so the rejecting path has no negative test yet. `dropping_private_dispatcher_releases_queued_nodes_without_a_cycle` covers the adjacent cycle property
- Status: Needs investigation
- Acceptance: the gap is a missing test, not a missing control. Owner: module owner. Re-review when the unittest harness can express an expected panic; track it with `D-05` in `docs/design.md`

**T-03 — A detached provider is reopened, or its receipt completes early**
- Threat event: A late notification or a repeated detach re-registers a detached provider, or completion is published while an inspection reference is still live, causing teardown to free reachable memory.
- Asset: A-02, A-03
- Threat provider: trusted-kernel-caller
- Trigger: notify or detach racing an in-flight inspection, or a caller attempting to complete the receipt itself
- Impact: Critical — use-after-free of a node still inside a list
- Likelihood: n/a (enforced by invariants I-01, I-03)
- Mitigation: detached and inspecting-detached are terminal, only the first detach closes accounting, the receipt counts references released outside the lock, and callers may only observe or wait on it
- Verification: `detach_from_every_live_state_is_terminal`, `detach_waits_for_inspection_and_ignores_backlog_notices_and_drop_retry`, `detach_after_state_finish_still_waits_for_reference_retirement`, `detachment_wakes_after_unlock_exactly_once_in_both_finish_orders`, `idle_detach_receipt_is_durable_and_late_notices_do_not_reopen_source`, `only_detach_transition_owner_can_publish_completion`, `detach_interleavings_match_independent_model`
- Status: Mitigated

**T-04 — An acquired execution borrows the temporary inspection reference**
- Threat event: An adapter returns an execution that borrows the provider it was handed, causing the callback to read freed management storage after the inspection retires.
- Asset: A-01, A-02
- Threat provider: malicious-callback
- Trigger: `acquire` capturing the inspection's temporary borrow instead of a self-sufficient value
- Impact: Critical — dangling read inside a later callback
- Likelihood: Low (requires a defective adapter)
- Mitigation: the contract requires `Execution` to be valid after the inspection and its reference retire, and the dispatcher releases the inspection reference and finishes the provider turn before the callback is entered, so a correct implementation cannot depend on it. No type-level enforcement exists
- Verification: `owned_execution_outlives_last_source_reference_and_cleans_up_once`, `borrowed_execution_survives_source_retirement_while_external_owner_lives`, `final_source_payload_is_destroyed_before_inspection_acknowledgement`, `source_turn_is_finished_before_execution_enters_callback`
- Status: Accepted with rationale
- Acceptance: the property is a caller obligation across B-02; this crate's tests establish that the ordering is what the contract asks for, not that a caller obeys it. Owner: the integrating queue layer. Re-review if an adapter is ever added outside `kworkqueue_ng`

**T-05 — A callback, destructor or wake re-enters while a service lock is held**
- Threat event: Caller code reached during a critical section takes the same lock or the reverse order, causing deadlock.
- Asset: A-01, A-02, A-04
- Threat provider: trusted-kernel-caller
- Trigger: an adapter or payload destructor that notifies, detaches or acquires a worker lock
- Impact: High — the CPU's capacity stops
- Likelihood: n/a (enforced by invariant I-04 and the lock order)
- Mitigation: claim, callback, payload destruction and wake delivery all run outside every service lock; the order dispatch → workers and dispatch → provider completion is never reversed, which is what makes a re-entrant notify take a different, non-conflicting lock path
- Verification: `unfinished_inspection_retries_without_duplicate_membership`, `overlapping_return_and_next_inspection_have_distinct_cleanup_duties`, `queued_and_selected_turns_keep_payload_until_unlocked_release`, `detach_after_state_finish_still_waits_for_reference_retirement`
- Status: Mitigated

**T-06 — A worker is activated before its phase is published, or a slot is reused while its task runs**
- Threat event: The manager starts or recycles a slot whose state has not been made visible, causing two owners of one worker.
- Asset: A-04, A-05
- Threat provider: interrupt/other-CPU
- Trigger: a race between reservation, task publication and exit reaping
- Impact: High — capacity overflow past the fixed limit, or a task whose owner has been dropped
- Likelihood: n/a (enforced by the slot state machine)
- Mitigation: `Creating` reserves before allocation and `Prepared` precedes activation, capacity is released only after an observed exit and reference release, and the disposal path returns an unactivated attempt to empty
- Verification: `worker_start_owns_progress_after_prepared_publication`, `manager_retires_excess_and_reaps_before_capacity_reuse`, `unstarted_disposal_releases_exactly_its_reservation`, `wake_and_retirement_have_exclusive_outcomes`, `normal_runtime_waits_for_baseline_and_joins_on_stop`
- Status: Mitigated

**T-07 — A sleeping callback is mistaken for an idle worker**
- Threat event: Idle policy retires an entity that is still running a callback, causing work to be abandoned mid-flight.
- Asset: A-04, A-05
- Threat provider: trusted-kernel-caller
- Trigger: a long callback while retirement is due
- Impact: Critical — capacity removed underneath a running occurrence
- Likelihood: n/a (enforced by the slot state machine)
- Mitigation: occupied spans the callback and its cleanup, only a parked worker is a retirement candidate, and retirement additionally requires that another idle worker remains
- Verification: `idle_retirement_does_not_free_occupied_or_exiting_capacity`, `one_worker_limit_keeps_the_baseline`, `manager_single_worker_limit_preserves_baseline`, `normal_worker_retained_demand_progresses_while_callback_sleeps`, `idle_deadline_matches_retirement_policy`
- Status: Mitigated

**T-08 — A notification or stop request reaches a service that is not ready**
- Threat event: A producer notifies a service whose runtimes were never established, or a bottom-half notification targets a CPU whose action is not installed, causing silently unattended demand.
- Asset: A-06, A-07
- Threat provider: interrupt/other-CPU
- Trigger: early submission, hotplug, or an integrator that prepared without registering actions
- Impact: High — accepted work that never runs
- Likelihood: Low (requires an integration ordering error)
- Mitigation: establishment is all-or-nothing over the boot-CPU map, preparation reports an absent CPU as a public error, and a prepared waker is only a handle rather than a claim of ownership; hotplug is not supported, so no CPU can appear unprepared by design
- Verification: `normal_services_cover_boot_cpus_and_join_all`, `normal_services_roll_back_each_failed_startup_prefix`, `prepared_bh_services_cover_both_priorities_on_every_cpu`, `prepared_bh_services_release_every_failed_prefix`, `prepared_bh_service_reports_public_cpu_error`, `normal_notification_can_outlive_quiescent_service`
- Status: Accepted with rationale
- Acceptance: registration and ordering belong to integration (boundary B-03), and this crate cannot observe an action that was never installed. Owner: system integrator. Re-review when CPU hotplug support lands

**T-09 — A bottom-half pass runs on the wrong CPU, in hardirq, or concurrently with itself**
- Threat event: A caller or handler enters `run_pass` outside softirq context, on another CPU, or twice at once, causing two selections from one domain.
- Asset: A-01, A-02, A-07
- Threat provider: interrupt/other-CPU
- Trigger: a hard interrupt preempting a softirq action, a waker installed on the wrong CPU, or a provider that does not serialize passes
- Impact: Critical — concurrent mutation of one list, which breaks invariant I-01
- Likelihood: n/a (enforced by runtime validation)
- Mitigation: the pass validates effective softirq context and the expected CPU before selecting anything and returns a typed error instead of proceeding, and pass serialization is stated as a provider obligation at B-03
- Verification: `bh_service_rejects_invalid_context_and_retains_budget_continuation`, `bounded_pass_preserves_rotation_across_budget_exits`
- Status: Accepted with rationale
- Acceptance: the context and CPU checks are enforced here; the exclusion of two concurrent passes for one domain is the softirq provider's, which this crate cannot observe from inside. Owner: `kirq` action provider. Re-review if a second caller is permitted to enter a pass

**T-10 — A stop or provider request arrives before the manager is running**
- Threat event: The whole-service stop request or new demand is published while the manager task has not started, causing the request to be forgotten.
- Asset: A-04, A-05, A-08
- Threat provider: trusted-kernel-caller
- Trigger: teardown racing start-up, or demand published during the first idle pass
- Impact: High — a service that will not quiesce, or demand nobody serves
- Likelihood: n/a (enforced by retained state)
- Mitigation: the stop request and provider demand are retained rather than signaled once, a positive recheck interval lets the manager observe worker exit, and a stop caller joins independently of the manager it is stopping
- Verification: `manager_retains_stop_requested_before_startup`, `manager_consumes_demand_published_before_startup`, `normal_services_join_started_prefix_on_entry_no_memory`, `all_parked`, `manager_stopped_service_never_recreates_baseline`
- Status: Mitigated

**T-11 — The service is dropped instead of stopped, or stopped from its own worker**
- Threat event: An owner releases the last reference expecting teardown, or a callback calls stop on the service running it, leaving live tasks or a self-join deadlock.
- Asset: A-04, A-05, A-06
- Threat provider: trusted-kernel-caller
- Trigger: reliance on `Drop`, or a callback that stops its own service
- Impact: High — tasks outlive their owner, or a join that never returns
- Likelihood: Low (contract violation)
- Mitigation: there is no blocking drop, an explicit joined stop is required, the invalid context is rejected before any stop effect, and a runtime's stop is scoped to its own owner
- Verification: `normal_runtime_stop_is_scoped_to_its_owner`, `normal_services_reject_before_startup`, `start_manager` entry-failure rollback in `normal_runtime_unittest.rs`
- Status: Accepted with rationale
- Acceptance: making drop fallible or asynchronous is not possible for a task-owning service, so the protocol is documented rather than enforced. Owner: whoever retains the service. Re-review if an async teardown API is added

**T-12 — A callback never returns, or demand exceeds the fixed capacity**
- Threat event: A caller's callback blocks forever, or sustained demand outgrows the slot limit, causing this CPU's capacity to stop.
- Asset: A-04, A-07
- Threat provider: malicious-callback
- Trigger: defective callback logic, or demand above the configured limit
- Impact: Medium — service unavailability, no corruption
- Likelihood: Low (requires a defective caller)
- Mitigation: the slot table is bounded, demand beyond it is retained rather than refused, retirement never touches an occupied entity, and the other domain's turn budget is separate so bulk work cannot consume urgent work's allowance
- Verification: `manager_creates_for_retained_demand_and_respects_capacity`, `normal_growth_notification_does_not_spin_when_capacity_is_full`, `retained_empty_demand_does_not_make_a_single_turn_loop`, `check_capacity`
- Status: Accepted with rationale
- Acceptance: forced termination of a callback would require unwinding a stack this crate does not own, which is why `docs/requirements.md` lists it under non-promises. Owner: callback author. Re-review if cancellation or a rescuer entity is introduced

**T-13 — The exported `Sync` claim is invalidated by a future edit**
- Threat event: A maintainer adds mutable state to a provider, or reads it outside the owner lock, making the exported `Sync` claim false while every caller keeps trusting it.
- Asset: A-01
- Threat provider: trusted-kernel-caller
- Trigger: a change to `ProviderRegistration` fields or to any method that touches them
- Impact: Critical — data race across CPUs
- Likelihood: Low (maintenance hazard rather than a runtime path)
- Mitigation: the state and links fields are private to the module, all mutable access goes through the locking methods listed in the unsafe inventory, and the `// SAFETY:` comment enumerates each condition so an edit that breaks one has to be reconciled with it
- Verification: review-only: module owner, 2026-12-03, as a code-review checklist item at `src/dispatch.rs`; no test can observe a claim about future code
- Status: Accepted with rationale
- Acceptance: the residual exposure is review discipline. Owner: module owner. Re-review on any change to the provider's fields or to the locking methods

**T-14 — The adapter traits state their obligations only in prose**
- Threat event: An implementor treats `acquire` as allowed to block, to hold a management lock, or to return an execution that borrows the receiver, because the traits are safe traits and nothing rejects the implementation.
- Asset: A-01, A-02
- Threat provider: malicious-callback
- Trigger: a second queue implementation written without reading the contract comments
- Impact: Critical — the soundness of every claim in `T-01`, `T-04` and `T-05` depends on those obligations holding
- Likelihood: Low today, since exactly one implementation exists in `kworkqueue_ng`
- Mitigation: each obligation is written on the trait and the associated items, the inspection API gives the adapter no lock to hold, and this document names the boundary; there is deliberately no type-level enforcement
- Verification: review-only: module owner, 2026-12-03. `execution_unittest.rs` models a defective-but-conformant adapter, not a contract-breaking one
- Status: Needs investigation
- Acceptance: not accepted yet. Declaring `ExecutionProvider` an `unsafe trait` would move the obligation into `# Safety`, which `clippy::missing_safety_doc` then makes a reviewer's explicit act rather than a readable comment; the alternative is a lint that checks the returned type does not borrow the receiver. Owner: module owner with the queue-layer owner. Decide before a second implementation is written

**T-15 — A cooperative service acknowledges a freeze too early**
- Threat event: A worker reports itself frozen while an occurrence is selected or a callback is running, causing the transaction to reason about device state that is mid-update.
- Asset: A-04, A-05, A-08
- Threat provider: hardware-fault
- Trigger: a checkpoint placed inside a locked region or before cleanup, or an ordinary work wake treated as a freeze release
- Impact: Critical — torn device state during suspend
- Likelihood: n/a (enforced by checkpoint placement)
- Mitigation: checkpoints sit at the top of the worker loop and at idle boundaries, outside both locks and after the previously acquired execution returned; freeze and work notifications stay independent, so published demand cannot release a freeze; a missing callback completion makes the coordinator time out rather than succeed
- Verification: `cooperative_worker_confirms_only_after_claimed_callback_finishes`, `cooperative_idle_worker_freezes_without_work_and_defers_new_demand_until_thaw`, `cooperative_manager_freezes_idle_and_defers_stop_until_thaw`, `default_idle_worker_does_not_implicitly_acknowledge_freezing`, `public_normal_services_policy_is_explicit_and_default_remains_nonfreezable`, `smp_cooperative_workers_hold_work_on_distinct_cpus_and_resume_each_round`
- Status: Mitigated

**T-16 — A cooperative set is bound to a provider that needs a frozen task**
- Threat event: A caller chooses the cooperative policy for a service whose callback waits on power-management, RTC or recovery work, which by then is frozen, causing the freeze to time out.
- Asset: A-04, A-08
- Threat provider: trusted-kernel-caller
- Trigger: policy selection by an integrator who has not audited every bound provider
- Impact: Medium — a suspend that fails and must be aborted, with no corruption
- Likelihood: Medium (the mistake is easy to make and the failure appears far from its cause)
- Mitigation: the policy is fixed for a whole prepared service set before publication, defaults stay non-freezing, there is no mutable per-queue switch and no inference from names, and the requirement is stated as a caller precondition
- Verification: `default_policy` rejection probe in `normal_unittest.rs`, `public_normal_services_policy_is_explicit_and_default_remains_nonfreezable`, `cooperative_manager_freezes_idle_and_defers_stop_until_thaw`
- Status: Accepted with rationale
- Acceptance: no runtime check can see a callback's external dependencies, so this is a documented caller obligation with a bounded failure. Owner: the integrator selecting the policy. Re-review if a dependency declaration API is added

## Failure Mode and Effects Analysis

| ID | Item / function | Failure mode | Cause | Local effect | Final effect | Severity | Detection | Handling | Verification |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| F-01 | normal start-up | some CPU runtimes established, then a later one fails | task or timer facility unavailable | partially built collection | no half-built service is published | 2 | returned error | stop and join the successful prefix in reverse order, then return the original error | `normal_services_join_started_prefix_on_entry_no_memory` |
| F-02 | bottom-half preparation | a CPU disappears during preparation | boot-CPU map disagreement | detached per-CPU storage | no action was ever published | 3 | returned error | ordinary ownership releases every prepared entry | `prepared_bh_services_release_every_failed_prefix` |
| F-03 | capacity selection | no slot available for new demand | fixed limit reached | claim finds nothing | accepted demand waits, never refused | 3 | observed backlog | demand is retained and retried on a later activation or wake | `check_capacity` |
| F-04 | idle retirement | the idle deadline exceeds the timer range | far-future monotonic comparison | deadline cannot be programmed | worker stays usable instead of retiring early | 4 | arithmetic check | the unrepresentable deadline is omitted | `idle_deadline_checks_timer_and_arithmetic_limits` |
| F-05 | detachment | receipt still pending when the caller wants to free memory | inspection reference released outside the lock | completion not yet published | caller waits instead of freeing reachable memory | 2 | receipt state | the receipt counts that reference; queue shutdown drains separately | `detach_after_state_finish_still_waits_for_reference_retirement` |
| F-06 | worker start-up | a reserved slot never activates | allocation or publication failure | reservation held | disposal returns exactly that reservation | 3 | returned error | unactivated attempt returns the slot to empty | `unstarted_disposal_releases_exactly_its_reservation` |

## Failure Handling

Recoverable conditions are typed: `RuntimeError` for start-up and stop on the normal side,
`BottomHalfPrepareError` for preparation, and `BottomHalfRunError` for a pass rejected before
any work is acquired. Internal contradictions are not recoverable: a foreign provider identity,
an impossible state transition, or a conservation count that disagrees panics, and panics from
the adapter, the callback, payload cleanup or a waker propagate without recovery.

Allocation follows the context that needs it. The fixed tables and the manager entry allocate
with reclaim-safe flags in a sleepable task context, holding no service lock and no lock that a
reclaim, I/O or filesystem callback would need. Running out of memory returns before activation,
notification installation and worker reservation, the unpublished tables and wakes are dropped,
and already-started CPU runtimes are stopped and joined. Capacity growth is not yet fallible:
losing a reserved worker without a progress or retry protocol could strand retained demand or a
start-up readiness wait, and that is recorded as known debt rather than as handled behaviour.

The test suite injects an entry-preparation failure to check that the unpublished service is
released and that a fresh runtime starts afterwards, and injects memory failure at every
startup prefix in the collection tests to check release after joined rollback. Those tests do
not force allocator-wide exhaustion and do not claim whole-startup out-of-memory safety. The
fixed-table tests reject an overflowing capacity before entry preparation, reject invalid flags,
and confirm that empty optional slots release a subsequently installed owner exactly once without
invoking it; they do not inject allocation failure at each individual table reservation. The
empty-slot initializer writes an empty value into every element before the transfer, runs no
callback, and has no fallible step after reservation, so a failure drops owners while the task
slots are still empty and cleanup neither joins a task nor invokes a worker lifecycle action.

## Privacy and Limits

Payloads are opaque kernel data owned by the caller: this crate neither parses nor logs them,
so there is no user content to protect and no privacy surface of its own.

Assumed rather than guaranteed, and each one is a dependency trust listed above: the boot-CPU
map stays immutable for the life of a prepared service, `kspin` pinning holds a worker on its
CPU, `ktask` publishes task exit before the reference is released, `kirq` reports effective
softirq context, and `kipi` delivers without allocating.

Explicitly not provided: CPU hotplug adaptation, forced callback cancellation or termination,
panic-unwind recovery, progress guarantees under memory reclaim, wall-clock bounds, and any
support for a non-maskable interrupt context. Published task exit is not evidence that the
upstream deferred finaliser has released a task stack.

## Verification Map and Sign-off

| Threat | Evidence | Status | Owner and re-review |
| --- | --- | --- | --- |
| T-01 | dispatch and park tests listed above | Mitigated | module owner; on any change to the dispatch state table |
| T-02 | review-only; negative test blocked by the no_std `should_panic` limitation | Needs investigation | module owner; when the unittest harness supports expected-panic tests, together with `D-05` |
| T-03 | detachment suite | Mitigated | module owner; on any change to detachment accounting |
| T-04 | execution suite | Accepted with rationale | queue-layer owner; before a second adapter implementation |
| T-05 | inspection and release tests | Mitigated | module owner; on any change to lock order |
| T-06 | pool and runtime lifecycle tests | Mitigated | module owner; on any change to the worker state table |
| T-07 | retirement tests | Mitigated | module owner; on any change to the idle policy |
| T-08 | services and preparation coverage tests | Accepted with rationale | system integrator; when hotplug is supported |
| T-09 | context rejection test; serialization is a provider duty | Accepted with rationale | `kirq` action provider; if a second pass entry appears |
| T-10 | manager retention tests | Mitigated | module owner; on any change to stop signalling |
| T-11 | stop scoping and rejection tests | Accepted with rationale | service owner; if an asynchronous teardown API is added |
| T-12 | capacity and budget tests | Accepted with rationale | callback author; if cancellation or a rescuer is added |
| T-13 | review-only checklist at `src/dispatch.rs` | Accepted with rationale | module owner; on any change to the provider fields or locking methods |
| T-14 | review-only; one conformant adapter exists | Needs investigation | module owner with the queue-layer owner; decide before a second implementation |
| T-15 | cooperative freeze tests including the default-policy rejection | Mitigated | module owner; on any change to checkpoint placement |
| T-16 | default policy tests | Accepted with rationale | integrator choosing the policy; if a dependency declaration appears |

Reviewer checklist for this crate, in the order it should be applied: audit the provider
ownership identity check, every state and list transition, closure and count conservation, the
dispatch-before-worker lock order, what runs unlocked, the start-up rollback path, and the
task and timer drain. Tests exercise both pure transitions and real task lifecycles, so
system readiness, concrete work lifetime, and the no-allocation behaviour of a real interrupt
acceptance path are integration responsibilities rather than claims this crate can establish.
Two additions for the next reviewer: confirm that no new field was added to a provider without
reconciling the `// SAFETY:` comment (`T-13`), and confirm that the adapter traits still have
only one implementation while `T-14` remains open.
