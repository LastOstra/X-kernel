# kworkerpool_ng Requirements

## Status

Specification version: **1.1, approved 2026-12-03**.
Audience: execution-service integrators. This crate has no ordinary kernel
caller audience; its contracts exist for the queue-management layer above it.
Approver: WeiKang Guo (module owner).

Frozen at 1.1: an approved `IR`, `AR` or `SR` record is not rewritten in place. A
change to a promise goes through a new record that names the one it supersedes, so a
review conclusion reached against 1.1 stays readable after the change.

This document states observable needs and service guarantees. It is **not** an
implementation-compliance claim: existing code and passing unit tests neither
prove nor approve these requirements. A frozen specification is not a statement
about the current implementation.

Content split for this crate:

| Question | Owner document |
| --- | --- |
| What callers need and what counts as satisfied | this file |
| Which component provides it, and how the parts are arranged | `docs/design.md` |
| Which invariants make the unsafe code sound, and failure behavior | `docs/security.md` |
| How to call a specific function, its errors and panics | rustdoc in `src/` |

## Purpose and Boundary

### Purpose

Deferred work needs two kinds of execution capacity.

The first kind may sleep. Its entity count must follow actual demand: more
entities appear when demand rises, and idle ones retire. A fixed thread per
subsystem does not work, because the number of subsystems is not the number of
outstanding work items.

The second kind may not sleep. It runs on the way out of interrupt handling, and
every device on that CPU shares that path. So one item must not be able to
occupy it for as long as it likes: each activation processes a bounded number of
queue turns, then asks for another activation while work remains. Urgent work
must not wait behind bulk work, so this kind has two separate domains.

The two kinds are managed along different axes, which is why they cannot be
merged into one service: sleeping capacity is managed by **how many entities
exist**, and non-sleeping capacity is managed by **how much of the shared path
one activation may take**.

This crate provides both kinds, per CPU. It also tells the management layer when
demand may have become executable. That notification allocates nothing and runs
no business code.

The bound on non-sleeping execution governs the work this service releases. It
is not a promise about the whole interrupt-return path, which other users
outside this service also occupy.

### What This Service Is Not

| It does not | Who owns that |
| --- | --- |
| decide whether a submission is accepted, or reject duplicates | the queue-management layer |
| cancel, flush or drain work, or wait for an occurrence to finish | the queue-management layer. Stopping this service does join its own tasks and awaits detachment receipts; neither of those waits for a callback to complete |
| keep a deferred object alive, or decide when it may be released | the queue-management layer and its wrappers |
| interpret callback results, retry business failures, or run anything inline in the submitting context | the caller |
| own global registration, readiness or system startup ordering | the integrator |
| adapt to a processor appearing or disappearing, recover from a callback that fails to terminate, or guarantee progress under memory reclaim | out of scope for this revision |

### Roles

| Role | What it needs from this crate |
| --- | --- |
| **Integrator** (the layer binding queues to execution) | start and stop services with complete CPU coverage; connect a source of ready work to a domain; receive a one-shot capability to run an occurrence |
| **Queue-management layer** (consumer of that connection) | a stable way to say "demand exists" and to be told when capacity may act on it |
| Ordinary kernel callers | nothing directly: they use the queue layer, never this crate |

### Boundary With the Execution Provider

The management layer answers *whether* an occurrence may run. This crate answers
*where and when* it runs: which entity, in which domain, in which turn. Neither
side may decide the other's question, and the connection between them carries no
ownership of work objects in either direction.

## Concepts

Five terms must be fixed before the behavioral clauses can be read unambiguously.
Each entry states the confusion it prevents.

| Term | Meaning here | Why it needs defining |
| --- | --- | --- |
| **occurrence** | One accepted request to execute a given work item. A reusable work item produces many occurrences over its life, one at a time. | Without it, "the work is running" is ambiguous between the item and the single execution it was asked for. Duplicate-submission and cancellation rules are all stated per occurrence, not per item. |
| **activation** | One run of a non-sleeping domain on its CPU, from entry to return. | This is the unit the caller waits for and the unit that shares the interrupt-return path. Bounding anything else does not protect other devices. |
| **turn** | One inspection of one work source inside an activation. An activation contains several turns and stops at its bound. | Bounding activations would not help: one long source could consume a whole activation. Bounding turns is what makes several sources share one activation fairly. Any clause that says "bounded" must name which of these two it bounds. |
| **execution domain** | A place where work runs with a fixed context promise: sleeping (may block), or one of the two non-sleeping domains (may not). | Callers choose a promise, not a thread. Two domains must not share one turn budget, or the urgent promise collapses into a queue position. |
| **demand / capacity** | Demand: occurrences accepted and not yet finished. Capacity: execution entities that exist and could run. | These are routinely conflated. Having demand and capacity is not the same as progress, because capacity can be occupied; and having more capacity than demand is not a defect. Conflating them produces requirements that ask for more entities to fix a bound. |
| **turn budget** | The number of turns one activation of a non-sleeping domain may take, fixed when that domain is prepared. Each domain has its own budget. | "Allowance" is ambiguous and is not used here. The queue layer separately decides how many occurrences may be in progress for one scope on one CPU, which is not this service's quantity and is named nowhere in this document. |

Two derived words used below: an entity is **occupied** while it is running or
cleaning up an occurrence, **idle** while it holds no occurrence, and a
**baseline** is the minimum number of idle entities kept so that new demand does
not wait on entity creation.

## Interest Requirements

Each entry is a need as the role that has it states it, before analysis. An IR is
not verifiable on its own: the Analysis Requirements layer turns it into
statements that can be checked. Source names the situation the need came from, not
a document or a piece of code.

The entries run from the most basic to the most advanced. The first three are what
makes the service worth having at all; the next one is what keeps it honest; the
last four are what it takes to make it usable across a whole kernel.

### Existence

**IR-01 — Work that blocks needs a place to run**
- Statement: Accepted work that may block has somewhere to run.
- Source: A filesystem writeback item allocates memory and waits for I/O; a device
  reset item takes a lock that can sleep. Neither can run where it was accepted.
- Category: function | Priority: essential | Status: draft | Covered by: AR-01

**IR-02 — Work must not land on a CPU that has nowhere to run it**
- Statement: When the service comes up, either every CPU that can receive work has
  the requested execution capacity, or startup fails without publishing a partially
  covered service.
- Source: Early boot code submits before late initialization would have run. A
  service present on some CPUs only produces work that is accepted and never
  executed, which the submitter cannot distinguish from slow execution.
- Category: reliability | Priority: essential | Status: draft | Covered by: AR-02

**IR-03 — Saying "there is work" has to be possible from where work is accepted**
- Statement: The signal that demand exists is available from the same contexts in
  which work gets accepted, and producing it neither allocates nor runs business
  code on the spot.
- Source: Acceptance happens at interrupt level for a completion path and from an
  ordinary task for a batch path. Once an item is accepted, the execution side has
  to be told, and that telling happens in the accepting context. If it cost
  allocation, ran the item there, or could block, accepting from interrupt level
  would be either impossible or expensive, and running the item there would defeat
  the deferral entirely.
- Category: function, performance | Priority: essential | Status: draft | Covered by: AR-03

### Correctness

**IR-04 — One accepted occurrence is handed over once**
- Statement: When capacity acts on demand, the item handed to it is consumed, and
  the same occurrence is not handed to a second place to run.
- Source: An item that posts an event to user space produces a duplicate event if
  it is started twice from one acceptance. The management layer is the only place
  that knows whether an occurrence was already given away, and it needs the
  execution side to take exactly one item per claim.
- Category: function, safety | Priority: essential | Status: draft | Covered by: AR-04

### Isolation

**IR-05 — Work that cannot block runs on a path other devices also need**
- Statement: Work that cannot block is handled without occupying the interrupt
  return path for as long as it likes; one item cannot make another device wait an
  unbounded time.
- Source: A device completion path runs at the way out of interrupt handling on the
  CPU that took the interrupt. Every device attached to that CPU shares the path. A
  single long item there delays unrelated devices, including devices whose
  interrupt arrived while it was running.
- Category: reliability, performance | Priority: essential | Status: draft | Covered by: AR-05

**IR-06 — Important work must not wait behind routine work**
- Statement: Work that is on the critical path of a device is not queued behind work
  that is merely throughput work, and the two do not consume each other's share of
  the shared path.
- Source: An error or reset item decides how long a device stays unavailable; a
  batch item only moves data. When both are served from one place, a burst of batch
  work extends the outage.
- Category: reliability, performance | Priority: essential | Status: draft | Covered by: AR-06

### Governance

**IR-07 — The amount of capacity follows the amount of work, both ways**
- Statement: Execution capacity grows while outstanding demand exceeds what the
  existing capacity handles, and capacity established for a burst becomes available
  for other uses again once the burst has passed.
- Source: Subsystems are numerous, and most have one or two items outstanding at a
  time, so capacity sized by subsystem count either overbuilds or starves. On the
  same memory-constrained target, capacity that only ever grows converts a traffic
  peak into a permanent cost, and the peak is the only moment it was needed.
- Category: function, performance | Priority: conditional | Status: draft | Covered by: AR-07, AR-08

**IR-08 — A system-wide operation needs to be able to stop this work everywhere**
- Statement: A system transaction can bring this execution capacity to a state where
  it is paused, with no occurrence halfway through, and can bring it back.
- Source: A suspend or CPU-offline style operation needs a point at which no
  deferred item is in progress. If items can be left halfway when the operation
  reports completion, the operation cannot use the pause to reason about device
  state.
- Category: reliability | Priority: conditional | Status: draft | Covered by: AR-09

**IR-09 — A source being removed must reach a point where nothing still looks at it**
- Statement: Removing a work source reaches a point where no in-progress inspection of
  that source can still touch it, without waiting for an item's callback to finish, and
  without any later request resurrecting it.
- Source: The queue-management layer tears a queue down while other queues stay up, and
  needs to free the structures the source was reading. Callbacks on that source may be
  running long or blocking work elsewhere, so a removal that waited for them would be a
  shutdown path the caller cannot bound.
- Category: reliability, safety | Priority: essential | Status: draft | Covered by: AR-10

## Analysis Requirements

An AR takes an IR and settles the choices the IR leaves open, so the result can be
checked. The Analysis column records what was decided and what was rejected, which
is the part a reviewer needs to disagree with. An AR names no component: it still
says what is needed, not where it is done.

**AR-01 — Sleeping capacity exists and is reachable**
- Source: IR-01
- Statement: The service provides execution places where blocking is permitted, and
  an occurrence routed there runs to completion with its callback free to block.
- Analysis: IR-01 is the bare existence claim, so this AR adds only what makes it
  checkable: an occurrence actually arrives and can block there. How many places
  exist, and how that number moves, is IR-07 and is carried by AR-07 and AR-08, not
  assumed here.
- Category: function | Priority: essential | Status: draft | Covered by: SR-01

**AR-02 — Start-up coverage is all-or-nothing**
- Source: IR-02
- Statement: Establishing the service either provides the requested capacity on every
  CPU able to receive work, or fails and leaves nothing usable behind.
- Analysis: "Best effort plus a report" was considered and rejected. It keeps the
  failure IR-02 names and moves its detection to whoever remembers to read the
  report, which for early submissions is nobody. Partial construction left behind on
  failure is excluded for the same reason.
- Category: reliability | Priority: essential | Status: draft | Covered by: SR-02

**AR-03 — The demand signal costs nothing the caller cannot pay**
- Source: IR-03
- Statement: Notifying that demand exists returns immediately, allocates nothing,
  does not sleep, and executes none of the item's own logic in the caller.
- Analysis: IR-03 asks that the signal be available wherever work is accepted. Since
  acceptance happens at interrupt level, the signal's cost is part of the requirement
  rather than an implementation detail: allocation and sleeping are excluded
  outright, and running the item's logic in the caller would execute it in exactly
  the context the deferral exists to avoid.
- Category: function, performance | Priority: essential | Status: draft | Covered by: SR-03

**AR-04 — A handoff is unique**
- Source: IR-04
- Statement: Taking ready work yields a capability consumable once, and a second take
  of the same occurrence cannot yield another capability.
- Analysis: IR-04 asks for one handoff per occurrence. The guarantee is placed at the
  handoff rather than at execution, because the management layer can only avoid a
  second execution by holding something it knows is unique. What a consumer does with
  the capability is IR-04's problem only insofar as it can be handed twice.
- Category: function, safety | Priority: essential | Status: draft | Covered by: SR-04

**AR-05 — Non-sleeping capacity is bounded per activation, not per item**
- Source: IR-05
- Statement: One activation of non-sleeping capacity handles a bounded number of
  turns and requests another activation while work remains. Work still queued at the
  bound stays queued and is reached again on a later activation.
- Analysis: The bound has to sit on something the service controls. An item is
  unbounded by definition, so bounding items does not protect the shared path. The
  smallest unit that can be bounded is one turn of one source within one activation,
  which is why activation and turn are separate terms above. The bound governs what
  this service releases; the rest of the interrupt-return path is occupied by users
  outside this service and is not covered by it.
- Category: reliability, performance | Priority: essential | Status: draft | Covered by: SR-05, SR-06

**AR-06 — Two non-sleeping domains, each with its own turn budget**
- Source: IR-06
- Statement: Non-sleeping capacity is divided into two domains handled
  independently, so that progress in one does not depend on the backlog of the
  other, and each domain carries its own activation bound.
- Analysis: Ordering by importance inside one shared domain was rejected as
  insufficient: a queue position still lets a burst in the lower domain consume the
  whole turn budget of one activation. The separation therefore has to reach both
  the execution domain and the bound, otherwise IR-06 holds only while the backlog
  is short.
- Category: reliability, performance | Priority: essential | Status: draft | Covered by: SR-07

**AR-07 — Sleeping capacity grows under demand up to a ceiling**
- Source: IR-07
- Statement: Sleeping capacity grows while outstanding demand exceeds what the
  existing capacity can take, up to a limit set when the service is connected. A
  full capacity delays execution; it never causes a submission to be refused.
- Analysis: IR-07 says the number moves but not what bounds it, and an unbounded
  count trades a starved subsystem for an exhausted system, so a limit is set at
  connect time. What a full capacity means for the caller had to be settled as well:
  delay only, because refusing a submission hands the failure back to a subsystem
  that has no way to handle it.
- Category: function, reliability | Priority: essential | Status: draft | Covered by: SR-08

**AR-08 — Idle capacity returns to one idle baseline**
- Source: IR-07, against IR-01
- Statement: Sleeping capacity that stays unused is released while more than one idle
  entity exists, so that one idle entity always remains. Capacity currently handling an
  occurrence is never released. Releasing the entire capacity is a separate action,
  reserved for taking the whole service down.
- Analysis: IR-07's release half conflicts with the latency expectation of IR-01:
  releasing everything makes the next occurrence wait for capacity to be established
  again, releasing nothing makes a burst permanent. Keeping one idle entity is the
  resolution, and its size is fixed rather than configurable in this revision: a knob
  would only be worth having once a caller needs a different value, and none does.
  Occupied capacity is excluded because releasing it would violate the handoff of AR-04.
  Quiescent teardown is the one case that must go below the baseline, because the whole
  service is ending; conflating the two would either strand a task at stop or leave
  capacity behind after a burst.
- Category: function, performance | Priority: conditional | Status: draft | Covered by: SR-09, SR-10

**AR-09 — Pause happens where no occurrence is in progress**
- Source: IR-08
- Statement: Where a system transaction is configured, capacity stops taking new
  occurrences at a boundary between turns, resumes on request, and completion of the
  pause is reported only when no occurrence is in progress.
- Analysis: IR-08 asks for a pause with nothing halfway, which is only observable at
  a point where that is provably true. A boundary between turns is such a point; an
  arbitrary instant is not. Acknowledging the transaction while an occurrence is in
  progress is therefore excluded, not merely discouraged.
- Category: reliability | Priority: conditional | Status: draft | Covered by: SR-11

**AR-10 — Detachment is a one-shot, durable reachability gate**
- Source: IR-09
- Statement: Detaching a source closes it to further demand and yields a durable completion
  that is reported once the source's accounting is closed and no inspection reference to
  it is outstanding. The completion covers neither the execution already handed out nor a
  reference the producer still holds, and once detached a source is never reopened.
- Analysis: IR-09 wants removal without waiting for callbacks, which fixes the boundary of
  the guarantee exactly: what must be gone is the ability of an in-progress inspection to
  reach the source, not the work item's own lifetime. Two consequences were settled rather
  than left implicit. The producer's own reference and any occurrence already taken by an
  execution entity are excluded, because waiting for them would turn removal into the
  cancellation this service does not own. The gate is one-shot and durable, so a late
  notification cannot silently re-register a detached source, and the management layer must
  still drain accepted work on its own - detachment is not draining.
- Category: reliability, safety | Priority: essential | Status: draft | Covered by: SR-12

## Specified Requirements

Each SR is the form a reviewer can sign off on: a precondition that says when the
clause is live, a statement of required behavior, an observable criterion that
separates compliance from violation without reading the implementation, and the
boundary readers most often get wrong.

**SR-01 — Blocking callbacks run to completion**
- Source: AR-01
- Precondition: An occurrence has been handed to sleeping capacity.
- Statement: The occurrence runs its callback, and that callback may block for as
  long as it needs without the service losing the occurrence or the ones queued
  behind it.
- Verification: test|inspection
- Criterion: A callback held until an external signal completes normally once
  released, and the occurrences queued behind it are still present and run after it.
- Commonly misread as: A callback that blocks longer than some limit is a service
  failure, or gets timed out.

**SR-02 — Establishment is all-or-nothing**
- Source: AR-02
- Precondition: The integrator requests this service at a point where one or more
  CPUs are unable to host it.
- Statement: The request either provides the requested capacity on every CPU able to
  receive work, or fails and provides nothing usable.
- Verification: test|inspection
- Criterion: On a machine where one hostable CPU cannot be served, the request
  reports failure and no part of the service can be used afterwards; on a healthy
  machine, every online CPU answers for the service.
- Commonly misread as: A CPU missing from the service is filled in later by itself.

**SR-03 — Demand notification is context-safe**
- Source: AR-03
- Precondition: An occurrence became ready while the caller was in a task, a bottom
  half, or a hard interrupt handler.
- Statement: Telling this service that demand exists completes from any of those
  contexts without allocating, without blocking, and without running the
  occurrence's callback in the caller.
- Verification: test|inspection
- Criterion: The same notification succeeds from all three contexts; the callback of
  the notified occurrence is observed to run only on an execution entity, never in
  the context that notified.
- Commonly misread as: Notification also promises execution starts immediately.

**SR-04 — One occurrence, one handoff**
- Source: AR-04
- Precondition: Occurrences are ready and claims may arrive concurrently.
- Statement: Each claim yields at most one occurrence together with a capability
  consumable once; after that capability is consumed, another claim cannot yield the
  same occurrence again.
- Verification: test|inspection
- Criterion: Claims issued concurrently over N ready occurrences yield at most N
  capabilities, and each yielded occurrence is observed starting exactly once.
- Commonly misread as: Double handing is harmless because the second runner will
  find nothing to do.

**SR-05 — An activation is bounded in turns**
- Source: AR-05
- Precondition: More occurrences are ready in a non-sleeping domain than the bound
  allows.
- Statement: One activation handles a bounded number of turns, set when the service
  is connected, and then ends, requesting another activation while work remains.
- Verification: test|inspection
- Criterion: With a backlog larger than the bound, one activation is observed to
  handle a number of turns not exceeding the bound, and the remainder is reached by later
  activations on the same CPU.
- Commonly misread as: The bound interrupts a callback that is already running.

**SR-06 — Work left at the bound is retained**
- Source: AR-05
- Precondition: An activation ended because it reached its bound.
- Statement: Occurrences still ready at that point are kept and expected again; none
  is dropped and none is reported finished early.
- Verification: test|inspection
- Criterion: Over a burst larger than the bound, the number of completed occurrences
  equals the number accepted, and no accepted occurrence stays unexecuted while
  demand for it persists.
- Commonly misread as: Pushing work to a later activation is the same as discarding
  it under pressure.

**SR-07 — The two non-sleeping domains do not spend each other's turn budget**
- Source: AR-06
- Precondition: Both non-sleeping domains have been prepared on this CPU and the
  integrator has registered the interrupt actions that enter them; the bulk domain
  holds a backlog far larger than its bound while urgent work arrives on the same CPU.
- Statement: An occurrence in the urgent domain is reached without waiting on the
  bulk backlog, and turns spent in one domain do not reduce the other domain's
  turn budget.
- Verification: test|inspection
- Criterion: With the bulk backlog deep, an urgent occurrence submitted afterwards
  runs within the urgent domain's own bound-driven delay, and the bulk domain's
  per-activation turn count is unchanged by the urgent arrival.
- Commonly misread as: Ordering urgent work ahead inside a single domain provides
  the same separation.

**SR-08 — Sleeping capacity grows to its ceiling**
- Source: AR-07
- Precondition: Outstanding demand repeatedly exceeds what the current capacity can
  take.
- Statement: Sleeping capacity increases toward the ceiling configured at connect
  time while such demand persists, and a submission is never refused because
  capacity is full.
- Verification: test|inspection
- Criterion: Under sustained demand above the current count, the observed count
  rises to the ceiling; occurrences submitted at the ceiling are eventually
  executed rather than rejected.
- Commonly misread as: A full capacity is an error the caller has to handle.

**SR-09 — Idle capacity returns to one idle entity**
- Source: AR-08
- Precondition: Demand has stayed low enough that more than one entity is idle.
- Statement: Idle capacity is released while that leaves at least one idle entity, and
  only a request to take the whole service down releases the last one.
- Verification: test|inspection
- Criterion: After an idle period the observed count settles at one idle entity and does
  not fall further while the service runs; an occurrence submitted at that point is
  executed without waiting for new capacity to be established; after a whole-service
  stop the observed count is zero.
- Commonly misread as: idle release eventually reaches zero while the service is still
  running, or a whole-service stop keeps one entity alive.

**SR-10 — Occupied capacity is never released**
- Source: AR-08
- Precondition: Capacity is handling an occurrence while release conditions are
  otherwise met.
- Statement: Capacity handling an occurrence is not released, and release activity
  does not disturb that occurrence.
- Verification: test|inspection
- Criterion: A callback that blocks longer than the release trigger still completes
  normally, and idle release never takes the total below the occurrences in progress
  plus one.
- Commonly misread as: A release is a form of cancellation that the callback must
  survive. It is also not true that a stop releases an entity mid-callback: a stop joins
  the running occurrence first and retires the entity only afterwards.

**SR-11 — Pause completes only with nothing in progress**
- Source: AR-09
- Precondition: A system transaction requests a pause, and the service was established
  to cooperate with it, which binds only sources whose callbacks and payload cleanup
  finish without waiting on any other task that the transaction freezes.
- Statement: On a pause request the service stops handing out new occurrences, and
  reports the pause complete only when no occurrence is in progress; on resume it
  hands out occurrences again.
- Verification: test|inspection
- Criterion: While the pause is reported complete, no callback is observed running,
  and occurrences accepted before the pause but not started are executed after
  resume.
- Commonly misread as: A paused service also refuses submissions — acceptance is a
  decision of the queue-management layer, not of this service.

**SR-12 — Detachment completes once no inspection can reach the source**
- Source: AR-10
- Precondition: A detach has been requested for a source, and inspection references may
  still be in flight or released outside any lock.
- Statement: After the request, no new demand is recorded for that source, and completion is
  reported only once its accounting is closed and no inspection reference remains; a reported
  completion is never revoked by a later notification.
- Verification: test|inspection
- Criterion: Detaching from every reachable source state ends in a terminal state; an
  in-flight inspection delays the report until its reference is released; a notification that
  arrives after the report changes nothing and never re-registers the source; the report is
  made without waiting for an occurrence already handed out to finish.
- Commonly misread as: Detachment drains or cancels work already accepted, so a queue shutdown
  may use it in place of draining.

## Preconditions and Limitations

### What must already be true

Each precondition is a promise the integrator makes; a violated precondition is not
a defect of this service, and behavior under violation is not specified.

1. A work source exists, and the integrator can tell this service, without running
   anything of its own, whether that source currently has ready work and can hand it
   one ready occurrence at a time when asked.
2. Demand is recorded before the source is announced, so that an announcement never
   arrives ahead of the fact it reports.
3. The object carrying the connection between a source and a domain outlives every
   use of that connection, in both directions.
4. An accepted occurrence is not cancelled by dropping it while it is queued or in
   progress; whoever accepted it stays responsible for it until this service reports
   it finished.
5. Before the service stops, the integrator has stopped producing demand and has
   drained what it still needs executed.
6. For a non-sleeping domain, the integrator has registered the interrupt action that
   enters it. Preparation creates the domain but does not connect it to the interrupt
   system, so an unregistered domain never runs and reports nothing.
7. Callbacks terminate. A callback that never returns holds its capacity forever,
   and nothing in this service takes it back.
8. A callback whose own execution path can allocate from memory reserves it needs
   from is not placed on capacity that must survive memory pressure.

### Execution-context matrix

What each action of this service may be called from, and what it may not be
expected to do there.

| Action | Task | Bottom half | Hard interrupt | NMI |
| --- | --- | --- | --- | --- |
| Announce that demand exists | yes | yes | yes | no |
| Claim and run, sleeping capacity | yes — the only place it runs | no | no | no |
| Claim and run, non-sleeping capacity | no | yes | no; the handler only announces | no |
| Connect or disconnect a work source | yes, before the source is announced | no | no | no |
| Establish or tear down the service | yes, during early initialization | no | no | no |

The allocation and blocking exclusions of SR-03 apply to every yes in the announce
row. A non-sleeping activation is entered on the way out of interrupt handling, not
by the handler that was interrupted: the handler's only participation is the
announcement.

NMI is excluded without exception: this service does not run work from a
non-maskable context, and a caller in that context has no supported way to reach it.

### Limits of this revision

| Limit | Consequence for the integrator |
| --- | --- |
| The bound on non-sleeping capacity covers only what this service releases. | Interrupt-return latency is not fully attributable to this service; other users of that path are outside its control. |
| A CPU appearing after startup is not automatically covered. | The integrator extends coverage explicitly, or arranges that no work is routed to that CPU. |
| A CPU going away while its capacity is occupied is not recovered. | The integrator keeps work away from a CPU it is about to remove. |
| No progress guarantee under memory reclaim. | Work that must survive reclaim runs on capacity the integrator reserved for it. |
| Capacity is CPU-bound and not shared across CPUs. | An idle CPU cannot help a busy one; load must be spread by whoever chooses the CPU. |
| A refused announcement does not exist. | Announce cannot be told "no"; a source that cannot be accepted today is a programming error, not a runtime outcome. |
| The pause cooperation covers this service only. | The transaction must arrange other work on its own, or use a service that participates. |

## Non-Goals

Each entry says what this service does not promise, and whether that is out of scope
for the service entirely or simply not taken on by this revision.

| Not promised | Status | Who has it instead |
| --- | --- | --- |
| Accepting, rejecting or deduplicating a submission | permanently out of scope | the queue-management layer |
| Cancellation, flushing, draining, or waiting for an occurrence to finish | permanently out of scope | the queue-management layer |
| Keeping a deferred object alive, or deciding when it may be freed | permanently out of scope | the queue-management layer and its ownership wrappers |
| More than two degrees of execution separation | out of scope for this revision | none; a caller needing more asks for its own service |
| Spreading work across CPUs, or moving work off a busy one | out of scope for this revision | whoever chooses the target CPU |
| Making progress while the system is reclaiming memory | out of scope for this revision | the integrator, by reserving capacity |
| Running anything from a non-maskable interrupt | permanently out of scope | none; that context has no supported entry here |
| Reordering or prioritizing within one source | permanently out of scope | the queue-management layer, which owns ordering |
| A configurable idle floor, or more than one idle entity retained | out of scope for this revision | the integrator, by establishing a separate service set |
| Detachment as a form of cancellation or draining | permanently out of scope | the queue-management layer, which owns drain and cancellation (`SR-12`) |
| A throughput or latency figure | not set in this revision | see Performance Targets |

## Performance Targets

No numeric target is set in this revision.

Existing measurements of this service are reported as evidence about the current
implementation, not as commitments: they were taken on one machine, with one
workload, and the raw data is not held with this document. A future revision that
sets a target must state, together with the number, the workload that produced it,
the hardware and kernel configuration it was measured on, and what a caller should
conclude when the number is not met.

The properties this revision does commit to are not numeric: an announcement does not
allocate and does not block (SR-03), an activation handles no more than its bound
(SR-05), and a submission is never refused because capacity is full (SR-08). Where a
later revision turns one of these into a measured figure, the figure replaces the
claim only in the revision that states its conditions.

## Revision History

| Version | Date | Change | Approver |
| --- | --- | --- | --- |
| 1.1-draft | 2026-12-03 | Review round 1 (7 findings). Corrected a contract that the code does not implement: the idle floor is one fixed idle entity, not a connect-time value, and a whole-service stop is the only path that goes below it (`SR-09`). Added the missing chain for source detachment (`IR-09` → `AR-10` → `SR-12`), which the design relied on without a requirement behind it. Removed the queue-layer term "release allowance", which this service does not own, in favour of "turn budget" throughout. Added preconditions for interrupt-action registration, and for a cooperative freeze being bound only to sources whose cleanup does not wait on other frozen tasks. | WeiKang Guo |
| 1.0-draft | 2026-12-03 | First draft against CG-051 grade M: purpose and boundary, concepts, IR-01…IR-08, AR-01…AR-09, SR-01…SR-11, preconditions and context matrix, non-goals, performance statement. Replaces the earlier capability list, which had no traceable upstream need and whose one-shot handoff had no stated source. | — |
