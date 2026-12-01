// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;

use kcred::{CAP_KILL, Cred};
use kerrno::{KError, KResult};
use ksignal::{
    SigchldChildExitSignalInfo, SignalInfo, SignalNotification, Signo,
    api::{PreparedChildExitSignal as PreparedKsignalChildExitSignal, ProcessSignalManager},
};
use ktask::{KtaskRef, current};

use crate::{AsThread, Pid, Process, Thread, Tid, lookup};

/// Linux `kill_ok_by_cred()`: the sender's effective or real UID matches the
/// target's real or saved UID, or the sender holds effective `CAP_KILL` in the
/// target's user namespace.
fn kill_ok_by_cred(sender: &Cred, target: &Cred) -> bool {
    // `Cred` stores initial-namespace IDs, so these are kernel identity
    // comparisons; namespace-local display values never reach this helper.
    sender.euid() == target.suid()
        || sender.euid() == target.ruid()
        || sender.ruid() == target.suid()
        || sender.ruid() == target.ruid()
        || sender.has_cap_in(target.user_ns(), CAP_KILL)
}

fn signal_allowed(
    sender_process: &Arc<Process>,
    sender: &Cred,
    target_process: &Arc<Process>,
    target: &Cred,
    signo: Option<Signo>,
) -> bool {
    if Arc::ptr_eq(sender_process, target_process) {
        return true;
    }
    if kill_ok_by_cred(sender, target) {
        return true;
    }
    // Linux allows SIGCONT when both processes share a session.
    signo == Some(Signo::SIGCONT)
        && sender_process.group().session().sid() == target_process.group().session().sid()
}

fn current_sender() -> (Arc<Process>, Arc<Cred>) {
    (
        crate::current_user_thread().process().clone(),
        crate::current_cred(),
    )
}

fn check_against_target(
    process: &Arc<Process>,
    target: &Cred,
    signo: Option<Signo>,
) -> KResult<()> {
    let (sender_process, sender_cred) = current_sender();
    if signal_allowed(&sender_process, &sender_cred, process, target, signo) {
        Ok(())
    } else {
        Err(KError::OperationNotPermitted)
    }
}

/// Checks Linux `check_kill_permission()` for a process-directed signal.
pub fn check_process_signal(pid: Pid, signo: Option<Signo>) -> KResult<()> {
    let process = lookup::published_process(pid)?;
    let target = process.credentials_snapshot()?;
    check_against_target(&process, &target, signo)
}

/// Checks signal permission against an already resolved process.
pub fn check_process_ref_signal(process: &Arc<Process>, signo: Option<Signo>) -> KResult<()> {
    let target = process.credentials_snapshot()?;
    check_against_target(process, &target, signo)
}

/// Checks `tkill(2)`/`tgkill(2)` permission for a specific thread.
pub fn check_thread_signal(tgid: Option<Pid>, tid: Tid, signo: Option<Signo>) -> KResult<()> {
    let task = lookup::task(tid)?;
    let thread = task.try_as_thread().ok_or(KError::OperationNotPermitted)?;
    if tgid.is_some_and(|tgid| thread.pid() != tgid) {
        return Err(KError::NoSuchProcess);
    }
    check_against_target(thread.process(), &thread.real_cred(), signo)
}

fn send_signal_thread_inner(
    task: &KtaskRef,
    thread: &Thread,
    sig: impl Into<SignalNotification>,
) -> KResult<()> {
    let signal = thread.signal_manager();
    if signal.send_signal(sig)? {
        ktask::signal_task(task);
    }
    Ok(())
}

/// A prepared child-exit signal whose queueing and task interrupt are delayed.
///
/// Exit code uses this to decide and perform autoreap before exposing SIGCHLD
/// or waking a parent task that may be blocked in `wait*()`.
pub struct PreparedChildExitSignal {
    signal_manager: Arc<ProcessSignalManager>,
    prepared: PreparedKsignalChildExitSignal,
}

impl PreparedChildExitSignal {
    /// Returns whether the child should be automatically reaped.
    pub fn should_autoreap(&self) -> bool {
        self.prepared.should_autoreap()
    }

    /// Queues SIGCHLD after exit state and autoreap decisions are visible.
    pub fn commit(self) -> Option<Tid> {
        self.signal_manager.commit_child_exit_signal(self.prepared)
    }

    /// Commits the signal and interrupts the parent thread selected at commit time.
    pub fn commit_and_interrupt(self) {
        if let Some(tid) = self.commit()
            && let Ok(task) = lookup::task(tid)
        {
            ktask::signal_task(&task);
        }
    }
}

#[kiface::provide]
impl ksignal::CurrentThreadSignalIf {
    fn send_sig_current(signo: ksignal::Signo) -> KResult<()> {
        let task = current();
        let thread = task.try_as_thread().ok_or(KError::OperationNotPermitted)?;
        send_signal_thread_inner(
            &task,
            thread,
            SignalNotification::kernel_fallback(SignalInfo::new_kernel(signo)),
        )
    }
}

#[kiface::provide]
impl ksignal::ProcessSignalIf {
    fn send_to_process(pid: u32, sig: SignalInfo) -> KResult<()> {
        send_to_process(pid, Some(sig))
    }
}

/// Sends a signal to a process identified by PID.
///
/// A PID that is still published but has already exited (a not-yet-reaped
/// zombie) is a valid target: Linux discards the signal but reports success,
/// so `kill(2)` does not observe a spurious `ESRCH` before the parent reaps the
/// child. Only an unpublished PID yields `KError::NoSuchProcess`.
///
/// # Errors
///
/// Returns `KError::NoSuchProcess` for an unpublished PID or a live PID whose
/// runtime signal manager is already gone. PID zero selects the current user
/// process.
/// Returns WouldBlock for ordinary non-SI_USER realtime owner exhaustion,
/// before interrupting a task or publishing a pending signal.
pub fn send_to_process(pid: Pid, sig: Option<SignalInfo>) -> KResult<()> {
    send_notification_to_process(pid, sig.map(Into::into))
}

pub(crate) fn send_notification_to_process(
    pid: Pid,
    sig: Option<SignalNotification>,
) -> KResult<()> {
    let proc = lookup::published_process(pid)?;
    send_notification_to_process_ref(&proc, sig)
}

/// Sends a signal to a specific process object reference.
///
/// # Errors
///
/// Forwards `Process::signal_manager` errors when the runtime is gone.
/// Propagates WouldBlock from ordinary realtime queue admission.
/// A disappearing selected task is tolerated after queuing; this helper does
/// not itself check signal permissions.
pub fn send_to_process_ref(proc: &Arc<Process>, sig: Option<SignalInfo>) -> KResult<()> {
    send_notification_to_process_ref(proc, sig.map(Into::into))
}

pub(crate) fn send_notification_to_process_ref(
    proc: &Arc<Process>,
    sig: Option<SignalNotification>,
) -> KResult<()> {
    // A published but not-yet-reaped zombie still exists: Linux discards the
    // signal and reports success. Keeping the check here instead of only in
    // the PID path gives the checked group/broadcast loops the same semantics
    // and keeps them away from an already released runtime. Signal 0 takes the
    // same path and must also succeed without a signal manager.
    if proc.is_waitable_zombie() {
        return Ok(());
    }

    let signal_manager = proc.signal_manager()?;

    if let Some(sig) = sig {
        let signo = sig.signo();
        debug!("Send signal {signo:?} to process {}", proc.pid());
        let resume = signo == Signo::SIGCONT;
        if let Some(tid) = signal_manager.send_signal(sig)?
            && let Ok(task) = lookup::task(tid)
        {
            ktask::signal_task(&task);
        }
        // A continue resumes a stopped group regardless of whether it was
        // queued or disposition-handled: its defining effect is releasing
        // threads parked in the stop state, which queued delivery alone does
        // not reach.
        if resume {
            proc.resume_group_stop();
        }
    }

    Ok(())
}

/// Prepares child-exit `SIGCHLD` notification without publishing it yet.
///
/// # Errors
///
/// Forwards `Process::signal_manager` errors when the destination runtime is
/// gone, or `NoSuchProcess` after its signal configuration ownership is released.
/// The returned preparation must be committed after exit-state publication.
pub fn prepare_child_exit_to_process_ref(
    proc: &Arc<Process>,
    sig: SigchldChildExitSignalInfo,
) -> KResult<PreparedChildExitSignal> {
    let signal_manager = proc.signal_manager()?;
    let prepared = signal_manager.prepare_child_exit_signal(sig)?;
    Ok(PreparedChildExitSignal {
        signal_manager,
        prepared,
    })
}

/// Sends a signal to a process group.
///
/// # Errors
///
/// Returns `KError::NoSuchProcess` for an absent group and forwards process
/// delivery failures. Earlier group members may already have received the signal.
pub fn send_to_process_group(pgid: Pid, sig: Option<SignalInfo>) -> KResult<()> {
    let group = lookup::process_group(pgid)?;

    if let Some(sig) = sig {
        info!("Send signal {:?} to process group {}", sig.signo(), pgid);
        for proc in group.processes() {
            send_to_process(proc.pid(), Some(sig.clone()))?;
        }
    }

    Ok(())
}

/// Final Linux `kill(2)` result for a checked multi-target delivery.
///
/// Signal 0 only performs the existence and permission checks. For a real
/// signal, one successful delivery makes the call succeed even if another
/// authorized target's runtime disappeared before delivery. Without a
/// delivery, an authorized target's delivery error wins, then authorization
/// success, then an explicitly denied target (`EPERM`); if every candidate
/// vanished before the check, the target set no longer exists (`ESRCH`).
#[derive(Default)]
struct CheckedSignal {
    permitted: bool,
    denied: bool,
    delivered: bool,
    first_error: Option<KError>,
}

fn finish_checked_signal(has_signal: bool, result: CheckedSignal) -> KResult<()> {
    if has_signal && result.delivered {
        return Ok(());
    }
    if let Some(error) = result.first_error {
        return Err(error);
    }
    if result.permitted {
        return Ok(());
    }
    if result.denied {
        return Err(KError::OperationNotPermitted);
    }
    Err(KError::NoSuchProcess)
}

/// Sends a signal to the members of a process group after the Linux
/// per-target permission check. Denied members are skipped; the call fails
/// with `EPERM` when only denied members remain and with `ESRCH` when every
/// candidate disappeared, and succeeds once any authorized member has
/// actually received the signal.
pub fn send_to_process_group_checked(pgid: Pid, sig: Option<SignalInfo>) -> KResult<()> {
    let group = lookup::process_group(pgid)?;
    let has_signal = sig.is_some();
    let signo = sig.as_ref().map(SignalInfo::signo);
    let mut result = CheckedSignal::default();
    for proc in group.processes() {
        match check_process_ref_signal(&proc, signo) {
            Ok(()) => {}
            Err(error) if error == KError::OperationNotPermitted => {
                result.denied = true;
                continue;
            }
            // The member was reaped between the snapshot and the check.
            Err(_) => continue,
        }
        result.permitted = true;
        if let Some(sig) = &sig {
            match send_to_process_ref(&proc, Some(sig.clone())) {
                Ok(()) => result.delivered = true,
                Err(error) if error != KError::OperationNotPermitted => {
                    if result.first_error.is_none() {
                        result.first_error = Some(error);
                    }
                }
                Err(_) => {}
            }
        }
    }
    finish_checked_signal(has_signal, result)
}

/// Sends a signal to every eligible process (`kill(-1)`) after the same
/// per-target permission check.
pub fn send_to_all_processes_checked(sig: Option<SignalInfo>) -> KResult<()> {
    let current_pid = crate::current_user_thread().pid();
    let targets = broadcast_process_targets(current_pid);
    if targets.is_empty() {
        return Err(KError::NoSuchProcess);
    }
    let has_signal = sig.is_some();
    let signo = sig.as_ref().map(SignalInfo::signo);
    let mut result = CheckedSignal::default();
    for proc in &targets {
        match check_process_ref_signal(proc, signo) {
            Ok(()) => {}
            Err(error) if error == KError::OperationNotPermitted => {
                result.denied = true;
                continue;
            }
            // The target was reaped between the snapshot and the check.
            Err(_) => continue,
        }
        result.permitted = true;
        if let Some(sig) = &sig {
            match send_to_process_ref(proc, Some(sig.clone())) {
                Ok(()) => result.delivered = true,
                Err(error) if error != KError::OperationNotPermitted => {
                    if result.first_error.is_none() {
                        result.first_error = Some(error);
                    }
                }
                Err(_) => {}
            }
        }
    }
    finish_checked_signal(has_signal, result)
}

/// Sends a signal to a thread.
///
/// # Errors
///
/// Returns `KError::NoSuchProcess` for a missing TID or mismatched supplied
/// TGID, and `KError::OperationNotPermitted` if the task has no Thread runtime.
/// TID zero resolves the current task; `None` checks without queuing.
/// Propagates WouldBlock from ordinary realtime queue admission before any wake.
pub fn send_to_thread(tgid: Option<Pid>, tid: Tid, sig: Option<SignalInfo>) -> KResult<()> {
    send_notification_to_thread(tgid, tid, sig.map(Into::into))
}

pub(crate) fn send_notification_to_thread(
    tgid: Option<Pid>,
    tid: Tid,
    sig: Option<SignalNotification>,
) -> KResult<()> {
    let task = lookup::task(tid)?;
    let thread = task.try_as_thread().ok_or(KError::OperationNotPermitted)?;
    if tgid.is_some_and(|tgid| thread.pid() != tgid) {
        return Err(KError::NoSuchProcess);
    }

    if let Some(sig) = sig {
        debug!("Send signal {:?} to thread {}", sig.signo(), tid);
        send_signal_thread_inner(&task, thread, sig)?;
    }

    Ok(())
}

/// Delivers the `de_thread` sibling-sweep kill to `task`.
///
/// Deliberately bypasses the normal send path so it does not bump the
/// fatal-signal epoch: the execing thread orchestrates the sweep and must
/// survive it.
///
/// # Errors
///
/// Returns `KError::OperationNotPermitted` when `task` is not a user thread.
pub fn send_sweep_kill(task: &KtaskRef) -> KResult<()> {
    let thread = task.try_as_thread().ok_or(KError::OperationNotPermitted)?;
    if thread.signal_manager().deliver_sweep_kill() {
        ktask::signal_task(task);
    }
    Ok(())
}

/// Notifies the target thread after pending signals become deliverable.
///
/// Interruptible waits may resume; killable waits require pending SIGKILL.
/// Uninterruptible waits remain asleep until their event source wakes them.
///
/// # Errors
///
/// Returns `KError::NoSuchProcess` when a nonzero TID is not published.
/// TID zero interrupts the current task.
pub fn interrupt_thread(tid: Tid) -> KResult<()> {
    ktask::signal_task(&lookup::task(tid)?);
    Ok(())
}

/// Returns published processes that should receive a broadcast process-directed
/// signal.
///
/// Unreaped zombies are included: like a directly addressed or process-group
/// signal, a zombie the caller may signal counts as a successful target and
/// has its signal discarded by the shared delivery helper.
pub fn broadcast_process_targets(excluded_pid: Pid) -> alloc::vec::Vec<Arc<Process>> {
    lookup::published_processes()
        .into_iter()
        .filter(|proc| !proc.is_init() && proc.pid() != excluded_pid)
        .collect()
}
