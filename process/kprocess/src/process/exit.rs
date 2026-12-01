// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicU8, Ordering};

use kidentity::PidNamespace;
use kpoll::PollSet;
use ksignal::Signo;
use kspin::SpinNoIrq;
use ktime_types::TimeSpan;

use super::{INIT_PROC, Process};
use crate::{Pid, process_domain};

// An IRQ-safe spin lock, not a sleeping `Mutex`: the lookup runs inside the
// process-domain write critical section on the exit path.
kspin::static_lock! {
/// Child reapers of the non-root PID namespaces, keyed by namespace id —
/// the counterpart of Linux's `struct pid_namespace::child_reaper`.
///
/// Linux assigns a namespace's reaper in `copy_process()` when a fork
/// allocates PID 1 in that namespace (`is_child_reaper()`), and re-promotes
/// it in `find_child_reaper()` when the reaper dies. Entries hold weak
/// references: once the reaper process is gone the namespace is dying, and
/// adoption falls back to the global init — the namespace-teardown zap of
/// Linux `zap_pid_ns_processes()` is out of scope here.
static PID_NS_REAPERS: SpinNoIrq<BTreeMap<u64, Weak<Process>>> =
    SpinNoIrq::new(BTreeMap::new());
}

/// Registers `process` as the child reaper of `ns`.
///
/// Called from the fork path for the process that receives number 1 in a
/// namespace (Linux `is_child_reaper()`); the root namespace's reaper is
/// the global init and is never registered here.
pub(crate) fn register_child_reaper(ns: &Arc<PidNamespace>, process: &Arc<Process>) {
    PID_NS_REAPERS
        .lock()
        .insert(ns.id(), Arc::downgrade(process));
}

/// Returns `ns`'s registered child reaper while it is still alive **and
/// running**: an exited-but-unreaped zombie holds strong references (its
/// parent's child slot), yet adopting onto it would orphan the orphan
/// forever — nothing will ever wait it.
fn ns_child_reaper(ns: &Arc<PidNamespace>) -> Option<Arc<Process>> {
    let mut reapers = PID_NS_REAPERS.lock();
    // Prune reapers whose process is fully gone (weak upgrade failed) so
    // the table does not grow with every destroyed namespace.
    reapers.retain(|_, weak| weak.strong_count() > 0);
    let reaper = reapers.get(&ns.id())?.upgrade()?;
    (!reaper.is_exited()).then_some(reaper)
}

/// Returns whether `ns`'s registered reaper exists but already exited (a
/// zombie not yet reaped), so it cannot adopt orphans.
fn ns_reaper_is_exited(ns: &Arc<PidNamespace>) -> bool {
    let mut reapers = PID_NS_REAPERS.lock();
    reapers.retain(|_, weak| weak.strong_count() > 0);
    reapers
        .get(&ns.id())
        .and_then(Weak::upgrade)
        .is_some_and(|reaper| reaper.is_exited())
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProcessExitState {
    Running = 0,
    Zombie  = 1,
    Dead    = 2,
}

impl ProcessExitState {
    fn try_from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Running),
            1 => Some(Self::Zombie),
            2 => Some(Self::Dead),
            _ => None,
        }
    }

    fn raw(self) -> u8 {
        self as u8
    }
}

pub(super) struct AtomicProcessExitState(AtomicU8);

impl AtomicProcessExitState {
    pub(super) fn new(state: ProcessExitState) -> Self {
        Self(AtomicU8::new(state.raw()))
    }

    fn load(&self, ordering: Ordering) -> ProcessExitState {
        ProcessExitState::try_from_raw(self.0.load(ordering))
            .expect("invalid process exit state encoding")
    }

    fn compare_exchange(
        &self,
        current: ProcessExitState,
        new: ProcessExitState,
        success_order: Ordering,
        failure_order: Ordering,
    ) -> Result<ProcessExitState, ProcessExitState> {
        self.0
            .compare_exchange(current.raw(), new.raw(), success_order, failure_order)
            .map(|raw| {
                ProcessExitState::try_from_raw(raw).expect("invalid process exit state encoding")
            })
            .map_err(|raw| {
                ProcessExitState::try_from_raw(raw).expect("invalid process exit state encoding")
            })
    }

    fn store(&self, state: ProcessExitState, ordering: Ordering) {
        self.0.store(state.raw(), ordering);
    }
}

/// Process-exit publication mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProcessExitPublication {
    /// Publish the process as a waitable zombie for the parent.
    WaitableZombie,
    /// Skip the waitable zombie state and detach the process during exit.
    DetachedAutoreap,
}

impl ProcessExitPublication {
    fn autoreap(self) -> bool {
        matches!(self, Self::DetachedAutoreap)
    }
}

/// A zombie child whose parent changed during an exit transaction.
///
/// Collected under the process-domain lock and reported afterwards, outside it.
pub(crate) struct ReparentedZombie {
    /// The zombie that changed parent.
    pub(crate) child: Arc<Process>,
    /// The parent that now owns it.
    pub(crate) parent: Arc<Process>,
}

pub(crate) struct ProcessExitTransition<T> {
    pub(crate) parent: Option<Arc<Process>>,
    pub(crate) exit_signal: Option<Signo>,
    pub(crate) prepared_sigchld: Option<T>,
    pub(crate) autoreaped: bool,
    /// Orphaned zombie children this process handed to a new parent, in
    /// `reparent_leader()`'s sense: each is reported to that new parent with
    /// `SIGCHLD` once the exit transaction has been published.
    pub(crate) reparented_zombies: Vec<ReparentedZombie>,
    /// Tracees this process was ptracing, detached because the tracer is
    /// exiting. Released outside the domain lock so none stays parked in a
    /// tracer-stop with no tracer left to resume it.
    pub(crate) detached_tracees: Vec<Arc<Process>>,
}

struct ExitParentSnapshot {
    parent: Option<Arc<Process>>,
    exit_signal: Option<Signo>,
}

impl ExitParentSnapshot {
    fn same_contract(&self, current: &Self) -> bool {
        self.exit_signal == current.exit_signal
            && match (&self.parent, &current.parent) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Whether a wait scan should only observe or also consume a waitable child.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitReapMode {
    /// Report a waitable child without removing it from the parent relation.
    Peek,
    /// Consume one waitable zombie and detach it from the parent relation.
    Consume,
}

/// Which children a wait operation may observe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitChildSelector {
    /// Match any child process.
    Any,
    /// Match the child with this PID.
    Pid(Pid),
    /// Match children in this process group.
    Pgid(Pid),
}

/// Which child-exit signal class a wait operation may observe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitChildKind {
    /// Match children that report exit with `SIGCHLD`.
    Default,
    /// Match clone children that report exit with a signal other than `SIGCHLD`.
    Clone,
    /// Match both default and clone children.
    Any,
}

/// Result of scanning a process's children for a waitable exit.
#[derive(Debug)]
pub enum WaitChildScan {
    /// A matching waitable child was found.
    Ready(WaitedChild),
    /// No child matched the wait selector.
    NoMatchingChild,
    /// At least one child matched, but none is currently waitable.
    NoWaitableChild,
}

/// Stable wait result captured while holding the process-domain transaction lock.
#[derive(Debug)]
pub struct WaitedChild {
    process: Arc<Process>,
    pid: Pid,
    status: i32,
    total_utime: TimeSpan,
    total_stime: TimeSpan,
    consumed: bool,
    kind: WaitedKind,
}

/// Whether a wait result reports a termination or a job-control stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitedKind {
    /// The child exited and was reaped (or peeked under `WNOWAIT`).
    Exited,
    /// The child entered a group stop; it is reported but not consumed.
    Stopped,
}

/// Low byte of a wait status encoding a stop; the stopping signal is the high
/// byte. `0x7f` is the value `WIFSTOPPED` tests against.
const STOP_WAIT_STATUS_TAG: i32 = 0x7f;

/// A waitable child located during a scan, before its stable snapshot is built.
enum WaitFound {
    /// A zombie child that the exit branch may reap. `reap_parent` is the
    /// process whose children list holds the zombie: the waiting process for a
    /// natural child, or the real parent for a tracee reaped by its tracer.
    Exit {
        pid: Pid,
        child: Arc<Process>,
        reap_parent: Option<Arc<Process>>,
    },
    /// A live child reporting an unreported group stop.
    Stopped {
        pid: Pid,
        child: Arc<Process>,
        signo: i32,
    },
}

/// Encodes a stopping signal number into a wait status word.
pub(crate) fn stop_wait_status(signo: i32) -> i32 {
    (signo << 8) | STOP_WAIT_STATUS_TAG
}

impl WaitedChild {
    /// Returns the waited process identity.
    pub fn process(&self) -> &Arc<Process> {
        &self.process
    }

    /// Returns the waited PID.
    pub fn pid(&self) -> Pid {
        self.pid
    }

    /// Returns the wait status word to report to the caller.
    pub fn exit_code(&self) -> i32 {
        self.status
    }

    /// Returns the report class of this wait result.
    pub fn kind(&self) -> WaitedKind {
        self.kind
    }

    /// Returns the total user/kernel CPU time to charge to the parent.
    pub fn total_cpu_time(&self) -> (TimeSpan, TimeSpan) {
        (self.total_utime, self.total_stime)
    }

    /// Returns whether this wait result consumed the child.
    pub fn was_consumed(&self) -> bool {
        self.consumed
    }
}

impl Process {
    /// Returns `true` once the [`Process`] has exited.
    ///
    /// This remains true after the waitable zombie has been consumed so pidfd
    /// and live-process checks can continue to observe a stable exited state.
    pub fn is_exited(&self) -> bool {
        self.exit_state() != ProcessExitState::Running
    }

    /// Returns `true` if the process can currently be consumed by `wait*()`.
    pub fn is_waitable_zombie(&self) -> bool {
        self.exit_state() == ProcessExitState::Zombie
    }

    /// Returns `true` while a task is still attached to this process, i.e. it
    /// runs or is a zombie that has not been reaped — Linux
    /// `pid_has_task(pid, PIDTYPE_PID)`.
    ///
    /// Only a reaped (`Dead`) process has been detached from its pid, so
    /// reported-pid consumers such as pidfd fdinfo keep naming an
    /// exited-but-unreaped child and report absence afterwards.
    pub fn has_attached_task(&self) -> bool {
        self.exit_state() != ProcessExitState::Dead
    }

    pub(super) fn exit_state(&self) -> ProcessExitState {
        self.exit_state.load(Ordering::Acquire)
    }

    pub(super) fn exit_state_locked(
        &self,
        _domain: &process_domain::ProcessDomainWriteGuard<'_>,
    ) -> ProcessExitState {
        self.exit_state.load(Ordering::Acquire)
    }

    pub(crate) fn is_exited_locked(
        &self,
        domain: &process_domain::ProcessDomainWriteGuard<'_>,
    ) -> bool {
        self.exit_state_locked(domain) != ProcessExitState::Running
    }

    /// Returns the child-exit wait event for this process.
    pub fn child_exit_event(&self) -> &Arc<PollSet> {
        self.lifecycle.child_exit_event()
    }

    pub(crate) fn notify_child_exit(&self) {
        self.lifecycle.notify_child_exit();
    }

    /// Returns the process-exit notification source for poll registration.
    ///
    /// Notifications are hints, not stored readiness. Check [`Self::is_exited`]
    /// after registering and after every wake, including for late observers.
    pub fn exit_event(&self) -> &Arc<PollSet> {
        self.lifecycle.exit_event()
    }

    /// Adds reaped-child CPU time to this process's accumulated counters.
    pub(crate) fn accumulate_child_time(&self, utime: TimeSpan, stime: TimeSpan) {
        self.lifecycle.accumulate_child_time(utime, stime);
    }

    /// Returns accumulated reaped-children user and kernel time.
    pub fn child_time(&self) -> (TimeSpan, TimeSpan) {
        self.lifecycle.child_time()
    }

    /// Terminates the [`Process`] with the requested publication mode.
    pub(crate) fn exit_with_publication(self: &Arc<Self>, publication: ProcessExitPublication) {
        let transition = self.finish_exit_in_process_domain(publication, |_| None::<((), bool)>);
        crate::process_exit::notify_reparented_zombies(&transition.reparented_zombies);
    }

    /// Finishes process exit with child-exit signal policy prepared outside the
    /// process-domain write transaction.
    ///
    /// `prepare_sigchld` may be called more than once: if the sampled parent
    /// contract changes before the final commit, the prepared result is
    /// discarded and the exit path retries against the current parent.
    ///
    /// The closure must therefore be retry-safe. Any value returned for a
    /// non-committed retry attempt is dropped without a separate cancellation
    /// callback, so returned preparations must own cleanup through normal
    /// `Drop` or be cheap snapshots. Side effects inside the closure must be
    /// safe to observe even when the attempt that produced them is retried.
    pub(crate) fn finish_exit_in_process_domain<T>(
        self: &Arc<Self>,
        publication: ProcessExitPublication,
        prepare_sigchld: impl Fn(&Arc<Process>) -> Option<(T, bool)>,
    ) -> ProcessExitTransition<T> {
        self.finish_exiting_thread_runtime();
        loop {
            let snapshot = self.exit_parent_snapshot();
            let prepared = self.prepare_child_exit_signal_for_snapshot(&snapshot, &prepare_sigchld);
            let autoreap = publication.autoreap()
                || snapshot.parent.is_none()
                || prepared
                    .as_ref()
                    .is_some_and(|(_, should_autoreap)| *should_autoreap);
            let prepared_sigchld = prepared.map(|(prepared, _)| prepared);

            let (transition, notify_exit, retry) = {
                let domain = process_domain::write_lock();
                let current = self.exit_parent_snapshot_locked();
                if !snapshot.same_contract(&current)
                    && self.exit_state_locked(&domain) == ProcessExitState::Running
                {
                    (
                        ProcessExitTransition {
                            parent: current.parent,
                            exit_signal: current.exit_signal,
                            prepared_sigchld: None,
                            autoreaped: false,
                            reparented_zombies: Vec::new(),
                            detached_tracees: Vec::new(),
                        },
                        false,
                        true,
                    )
                } else {
                    let (state_changed, reparented_zombies, detached_tracees) =
                        self.finish_exit_locked(&domain, autoreap, current.parent.as_ref());
                    let prepared_sigchld = if state_changed {
                        prepared_sigchld
                    } else {
                        None
                    };

                    (
                        ProcessExitTransition {
                            parent: current.parent,
                            exit_signal: current.exit_signal,
                            prepared_sigchld,
                            autoreaped: autoreap && state_changed,
                            reparented_zombies,
                            detached_tracees,
                        },
                        state_changed,
                        false,
                    )
                }
            };

            if notify_exit {
                self.lifecycle.notify_exit();
            }
            if !retry {
                return transition;
            }
        }
    }

    fn exit_parent_snapshot(&self) -> ExitParentSnapshot {
        let _domain = process_domain::read_lock();
        self.exit_parent_snapshot_locked()
    }

    fn exit_parent_snapshot_locked(&self) -> ExitParentSnapshot {
        // The notification target is the wait parent: the tracer while a
        // tracee is reparented to it, otherwise the real parent. `exit_signal`
        // is a property of the real parent relation and is unchanged.
        let parent = self.wait_parent_locked();
        let exit_signal = self.parent_relation.exit_signal();
        ExitParentSnapshot {
            parent,
            exit_signal,
        }
    }

    fn prepare_child_exit_signal_for_snapshot<T>(
        &self,
        snapshot: &ExitParentSnapshot,
        prepare_sigchld: impl Fn(&Arc<Process>) -> Option<(T, bool)>,
    ) -> Option<(T, bool)> {
        if snapshot.exit_signal == Some(Signo::SIGCHLD) {
            snapshot.parent.as_ref().and_then(prepare_sigchld)
        } else {
            None
        }
    }

    fn finish_exit_locked(
        self: &Arc<Self>,
        domain: &process_domain::ProcessDomainWriteGuard<'_>,
        autoreap: bool,
        parent: Option<&Arc<Process>>,
    ) -> (bool, Vec<ReparentedZombie>, Vec<Arc<Process>>) {
        let reaper = self.find_child_reaper_locked();

        // A tracer's exit must detach every tracee still linked to it so none
        // is orphaned to a dead wait parent. The tracees stay in their real
        // parents' children lists; only the ptrace relationship is dropped.
        // Collected here, released outside the domain lock by the caller.
        let detached_tracees = self.exit_ptrace_locked(domain);

        if Arc::ptr_eq(self, &reaper) {
            return (false, Vec::new(), detached_tracees);
        }

        let exit_state = if autoreap {
            ProcessExitState::Dead
        } else {
            ProcessExitState::Zombie
        };
        if self
            .exit_state
            .compare_exchange(
                ProcessExitState::Running,
                exit_state,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return (false, Vec::new(), detached_tracees);
        }

        if autoreap {
            // The children slot lives under the real parent even while a
            // tracer is the notification target, so detach from there.
            let real_parent = self.parent_relation.parent();
            if real_parent.is_some() || parent.is_some() {
                let reap_from = real_parent.as_ref().or(parent);
                if let Some(reap_from) = reap_from {
                    Self::remove_child_from_parent_locked(domain, reap_from, self);
                }
            }
            self.clear_published_identity_locked(domain);
        }

        let mut reparented_zombies = Vec::new();
        loop {
            let Some(old_slot) = self.children.lock().pop_front() else {
                break;
            };
            let Some(child) = old_slot.snapshot() else {
                continue;
            };
            old_slot.clear();
            child.attach_to_parent_slot_locked(domain, &reaper, Some(Signo::SIGCHLD));
            if child.exit_state_locked(domain) == ProcessExitState::Dead {
                continue;
            }
            if child.exit_state_locked(domain) == ProcessExitState::Zombie {
                reparented_zombies.push(ReparentedZombie {
                    child,
                    parent: reaper.clone(),
                });
            }
        }

        (true, reparented_zombies, detached_tracees)
    }

    /// Selects the reaper that adopts this process's orphaned children.
    ///
    /// Linux `find_new_reaper()`: walk the parent chain from the exiting
    /// process upward and use the nearest child subreaper (`PR_SET_CHILD_
    /// SUBREAPER`). Container runtimes set themselves as subreapers so
    /// reparented container processes surface as their children instead of
    /// being adopted by init.
    ///
    /// Like Linux, the walk is bounded to the exiting process's PID namespace
    /// (`task_pid(reaper)->level == ns_level`): a subreaper in an outer
    /// namespace must not adopt orphans that belong to this namespace's own
    /// reaper. The fallback is likewise the ACTIVE namespace's child reaper
    /// (`pid_ns->child_reaper`, its PID-1 process) — for the root namespace
    /// that is the global init. A reaper that is already gone means the
    /// namespace is dying; Linux would zap it (`zap_pid_ns_processes()`),
    /// which is out of scope here, so adoption falls back to the global init
    /// as a documented approximation.
    fn find_child_reaper_locked(&self) -> Arc<Process> {
        #[expect(
            clippy::unwrap_used,
            reason = "CG-021-no-panic-on-reachable-failure: the initial process is published \
                      before any process can enter exit and reparent children"
        )]
        let init = INIT_PROC.get().unwrap();
        let active_ns = self.active_pid_namespace();
        let mut ancestor = self.parent_relation.snapshot().0;
        while let Some(process) = ancestor {
            if Arc::ptr_eq(&process, init) {
                break;
            }
            if !Arc::ptr_eq(&process.active_pid_namespace(), &active_ns) {
                break;
            }
            if process.is_child_subreaper() {
                return process;
            }
            ancestor = process.parent_relation.snapshot().0;
        }
        // Fallback: the active namespace's own child reaper (Linux
        // `pid_ns->child_reaper`, the namespace's PID-1 process); for the
        // root namespace none is registered and the global init, which IS
        // that namespace's reaper, applies.
        if let Some(reaper) = ns_child_reaper(&active_ns) {
            if !core::ptr::eq(Arc::as_ptr(&reaper), self) {
                return reaper;
            }
            Self::adopt_outside_namespace(self, init)
        } else if ns_reaper_is_exited(&active_ns) {
            // The namespace's registered reaper already exited (a zombie
            // nobody waited): it must not adopt either — walk past the
            // namespace boundary for the outer subreaper or the global
            // init, like the self-adoption case.
            Self::adopt_outside_namespace(self, init)
        } else {
            init.clone()
        }
    }

    /// Walks past the namespace boundary for an outer subreaper — the
    /// container runtime shim — falling back to the global init.
    ///
    /// This is the observable approximation of Linux's
    /// `zap_pid_ns_processes()`: when a non-root namespace's reaper exits
    /// (or is the dying process itself), it cannot adopt, and without
    /// namespace teardown the outer reaper takes the orphans instead.
    fn adopt_outside_namespace(father: &Process, init: &Arc<Process>) -> Arc<Process> {
        let mut ancestor = father.parent_relation.snapshot().0;
        while let Some(process) = ancestor {
            if Arc::ptr_eq(&process, init) {
                break;
            }
            if process.is_child_subreaper() {
                return process;
            }
            ancestor = process.parent_relation.snapshot().0;
        }
        init.clone()
    }

    /// Frees a waitable zombie [`Process`]. Removes it from the parent.
    ///
    /// This method panics if the [`Process`] is not in the waitable zombie
    /// state. Processes already marked `Dead` are handled by non-waitable reap
    /// paths and must not enter this path.
    #[cfg(unittest)]
    pub(crate) fn free(&self) {
        assert!(
            self.reap_waitable_zombie_from_parent(),
            "only waitable zombie process can be freed, pid: {}, current state: {:?}, parent: \
             {:?}, linked_in_parent: {}",
            self.pid(),
            self.exit_state(),
            self.parent().map(|parent| parent.pid()),
            self.is_linked_in_current_parent()
        );
    }

    #[cfg(unittest)]
    fn is_linked_in_current_parent(&self) -> bool {
        let _domain = process_domain::read_lock();
        let Some(parent) = self.parent_relation.parent() else {
            return false;
        };
        parent.children.lock().iter().any(|slot| {
            slot.snapshot()
                .is_some_and(|child| core::ptr::eq(child.as_ref(), self))
        })
    }

    pub(crate) fn reap_waitable_zombie_from_parent(&self) -> bool {
        let domain = process_domain::write_lock();
        if self.exit_state_locked(&domain) != ProcessExitState::Zombie {
            return false;
        }

        let Some(parent) = self.parent_relation.parent() else {
            return false;
        };

        if !Self::remove_child_from_parent_locked(&domain, &parent, self) {
            return false;
        }

        self.exit_state
            .store(ProcessExitState::Dead, Ordering::Release);
        self.clear_published_identity_locked(&domain);
        true
    }

    /// Collects the processes a wait on this one may report, each paired with
    /// the parent whose children list holds its slot (`None` for a natural
    /// child, reaped from this process).
    ///
    /// Two views are merged: natural children (including a TRACEME child, whose
    /// tracer is its real parent) and tracees attached from elsewhere. A
    /// reparented tracee is visible to its tracer and hidden from its real
    /// parent while traced, so each list is filtered on the reparenting relation
    /// to avoid reporting a tracee twice.
    fn wait_candidates(self: &Arc<Self>) -> Vec<(Arc<Process>, Option<Arc<Process>>)> {
        let mut candidates = Vec::new();
        {
            let children = self.children.lock();
            for slot in children.iter() {
                let Some(child) = slot.snapshot() else {
                    continue;
                };
                if child.ptrace_reparented_locked() {
                    continue;
                }
                candidates.push((child, None));
            }
        }
        {
            let ptraced = self.ptraced.lock();
            for slot in ptraced.iter() {
                let Some(child) = slot.snapshot() else {
                    continue;
                };
                if !child.ptrace_reparented_locked() {
                    continue;
                }
                let reap_parent = child.parent_relation.parent();
                candidates.push((child, reap_parent));
            }
        }
        candidates
    }

    pub(crate) fn scan_waitable_child(
        self: &Arc<Self>,
        selector: WaitChildSelector,
        kind: WaitChildKind,
        mode: WaitReapMode,
        report_stopped: bool,
    ) -> WaitChildScan {
        let domain = process_domain::write_lock();
        let (matched, found) = {
            let candidates = self.wait_candidates();

            let mut matched = false;
            let mut found = None;
            for (child, reap_parent) in candidates {
                if !Self::wait_selector_matches_child(&child, selector, kind) {
                    continue;
                }
                let pid = child.pid();
                matched = true;
                // A ptrace-stop is visible to the tracer without `WUNTRACED` and
                // is reported ahead of exit; claiming it consumes no reap.
                if let Some(signo) = child.take_ptrace_report() {
                    found = Some(WaitFound::Stopped { pid, child, signo });
                    break;
                }
                if child.exit_state_locked(&domain) == ProcessExitState::Zombie {
                    found = Some(WaitFound::Exit {
                        pid,
                        child,
                        reap_parent,
                    });
                    break;
                }
                // A live child in an unreported group stop is reported ahead of
                // the (still-running) exit check; the stop consumes no reap.
                if report_stopped && let Some(signo) = child.take_stop_report() {
                    found = Some(WaitFound::Stopped { pid, child, signo });
                    break;
                }
            }
            (matched, found)
        };

        let Some(found) = found else {
            return if matched {
                WaitChildScan::NoWaitableChild
            } else {
                WaitChildScan::NoMatchingChild
            };
        };

        match found {
            WaitFound::Stopped { pid, child, signo } => {
                let (own_utime, own_stime) = child.process_cpu_times();
                let (child_utime, child_stime) = child.child_time();
                WaitChildScan::Ready(WaitedChild {
                    process: child,
                    pid,
                    status: stop_wait_status(signo),
                    total_utime: own_utime.saturating_add(child_utime),
                    total_stime: own_stime.saturating_add(child_stime),
                    consumed: false,
                    kind: WaitedKind::Stopped,
                })
            }
            WaitFound::Exit {
                pid,
                child,
                reap_parent,
            } => {
                let exit_code = child.exit_code();
                // Report the reaped child's adjusted thread-group user/system
                // plus its own accumulated descendant totals. The group split is
                // already adjusted; the descendant totals were accumulated
                // adjusted at each reap.
                let (own_utime, own_stime) = child.process_cpu_times();
                let (child_utime, child_stime) = child.child_time();
                let waited = WaitedChild {
                    process: child.clone(),
                    pid,
                    status: exit_code,
                    total_utime: own_utime.saturating_add(child_utime),
                    total_stime: own_stime.saturating_add(child_stime),
                    consumed: mode == WaitReapMode::Consume,
                    kind: WaitedKind::Exited,
                };

                if mode == WaitReapMode::Consume {
                    // A natural child is removed from our own list; a tracee
                    // reaped by its tracer is removed from its real parent,
                    // whose children slot still links it.
                    let reap_from = reap_parent.as_ref().unwrap_or(self);
                    Self::remove_child_from_parent_locked(&domain, reap_from, &child);
                    // A reparented tracee leaves both the children slot and the
                    // tracer's tracee list once reaped.
                    if reap_parent.is_some() {
                        child.ptrace_unlink_locked(&domain);
                    }
                    child
                        .exit_state
                        .store(ProcessExitState::Dead, Ordering::Release);
                    child.clear_published_identity_locked(&domain);
                }

                WaitChildScan::Ready(waited)
            }
        }
    }

    fn wait_selector_matches_child(
        child: &Process,
        selector: WaitChildSelector,
        kind: WaitChildKind,
    ) -> bool {
        let selector_matches = match selector {
            WaitChildSelector::Any => true,
            WaitChildSelector::Pid(pid) => child.pid() == pid,
            WaitChildSelector::Pgid(pgid) => child.group_membership.group().pgid() == pgid,
        };
        if !selector_matches {
            return false;
        }

        match kind {
            WaitChildKind::Any => true,
            WaitChildKind::Default => child.parent_relation.exit_signal() == Some(Signo::SIGCHLD),
            WaitChildKind::Clone => child.parent_relation.exit_signal() != Some(Signo::SIGCHLD),
        }
    }

    pub(crate) fn detach_dead_from_parent(&self) -> bool {
        let domain = process_domain::write_lock();
        if self.exit_state_locked(&domain) != ProcessExitState::Dead {
            return false;
        }

        let Some(parent) = self.parent_relation.parent() else {
            return false;
        };

        let detached = Self::remove_child_from_parent_locked(&domain, &parent, self);
        if detached {
            self.clear_published_identity_locked(&domain);
        }
        detached
    }
}
