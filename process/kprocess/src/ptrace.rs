// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Ptrace-style cross-task access checks.

use alloc::sync::Arc;

use kcred::{CAP_SYS_PTRACE, Cred, PtraceAccessMode};
use kerrno::{KError, KResult};
use ksignal::{PtraceSignalAction, SignalInfo, Signo};
use ktask::KtaskRef;

use crate::{AsThread, Process, Thread, process_domain};

/// Installs the signal-delivery ptrace hook. Idempotent; called when tracing is
/// first established so a traced thread reports its pending signals before any
/// disposition is applied.
pub fn install_signal_hook() {
    ksignal::register_ptrace_signal_hook(signal_deliver_stop);
}

/// Decides how the current traced thread treats a signal about to be delivered.
///
/// An untraced thread or a `SIGKILL` is passed through untouched. Otherwise the
/// thread parks in a signal-delivery stop reporting `signo`; the signal number
/// the tracer resumes with selects delivery (`signo`), suppression (`0`), or
/// replacement (a different number).
fn signal_deliver_stop(signo: Signo, info: &SignalInfo) -> PtraceSignalAction {
    let thread = crate::current_user_thread();
    if !thread.ptrace().is_ptraced() || signo == Signo::SIGKILL {
        return PtraceSignalAction::Deliver;
    }
    let resumed = thread.ptrace_stop(signo as i32, info.clone());
    if resumed == 0 || resumed == signo as i32 {
        return if resumed == 0 {
            PtraceSignalAction::Suppress
        } else {
            PtraceSignalAction::Deliver
        };
    }
    Signo::from_raw(resumed)
        .map(|signo| PtraceSignalAction::Inject { signo })
        .unwrap_or(PtraceSignalAction::Suppress)
}

/// Establishes `tracer` as the ptrace wait parent of `target`, recording
/// `target` in the tracer's tracee list. The natural parent, the children slot,
/// and the `getppid` cache are left untouched, so `target` is still owned and
/// reaped through its real parent; only stop and exit reporting move to `tracer`.
pub fn link(tracer: &Arc<Process>, target: &Arc<Process>) {
    let domain = process_domain::write_lock();
    target.ptrace_link_locked(&domain, tracer);
}

/// Clears `target`'s ptrace relationship with its tracer and removes it from
/// the tracer's tracee list. Returns the previous tracer, if any. The caller
/// wakes a stopped tracee and cascades a zombie notification to the real parent
/// outside this lock.
pub fn unlink(target: &Arc<Process>) -> Option<Arc<Process>> {
    let domain = process_domain::write_lock();
    target.ptrace_unlink_locked(&domain)
}

/// Detaches every tracee still linked to `tracer`, so a tracer exit does not
/// orphan them. Returns the detached tracees for the caller to signal and notify.
pub fn exit_tracees(tracer: &Arc<Process>) -> alloc::vec::Vec<Arc<Process>> {
    let domain = process_domain::write_lock();
    tracer.exit_ptrace_locked(&domain)
}

/// Begins tracing `target` on behalf of `tracer`.
///
/// Marks every target thread traced and records `tracer` as the tracee's wait
/// parent. `seize` selects whether an initial stop is requested: a plain attach
/// queues a `SIGSTOP` so the tracee reports a first stop to the tracer, while a
/// seize attaches without disturbing the tracee's running state (a later
/// interrupt forces a stop).
pub fn attach(tracer: &Arc<Process>, target: &Arc<Process>, seize: bool) {
    install_signal_hook();
    link(tracer, target);
    for task in target.thread_tasks() {
        task.as_thread().ptrace().set_ptraced(true);
    }
    if !seize {
        let _ = crate::process_signals::send_to_process_ref(
            target,
            Some(SignalInfo::new_kernel(Signo::SIGSTOP)),
        );
    }
}

/// Forces a traced `target` to report a stop to its tracer without it being
/// triggered by an external signal, used to interrupt a seized tracee.
pub fn interrupt(target: &Arc<Process>) {
    let _ = crate::process_signals::send_to_process_ref(
        target,
        Some(SignalInfo::new_kernel(Signo::SIGSTOP)),
    );
}

/// Checks whether `caller` may inspect `target` using Linux
/// `PTRACE_MODE_READ_REALCREDS` semantics.
///
/// Threads in the same thread group may inspect each other. For a different
/// thread group, the caller's real UID/GID must match all of the target's
/// real, effective, and saved IDs, and the target's permitted capability set
/// must be a subset of the caller's permitted set. Effective `CAP_SYS_PTRACE`
/// overrides both checks for a different thread group.
///
/// # Errors
///
/// Returns [`KError::OperationNotPermitted`] when neither the identity and
/// capability check nor the privileged override permits access.
pub fn check_read_real_creds_access(caller: &Thread, target: &Thread) -> KResult<()> {
    if Arc::ptr_eq(caller.process(), target.process()) {
        return Ok(());
    }

    check_cross_process_access(caller, target, PtraceAccessMode::RealCreds)
}

/// `PTRACE_MODE_READ_FSCREDS` semantics -- what Linux's `/proc/<pid>/fdinfo`
/// permission hook uses. Threads in the same thread group may inspect each
/// other; for a different thread group the caller's filesystem UID/GID must
/// match all of the target's real, effective, and saved IDs, and the target's
/// permitted capability set must be a subset of the caller's effective set.
/// Effective `CAP_SYS_PTRACE` overrides both checks for a different thread
/// group.
///
/// # Errors
///
/// Returns [`KError::OperationNotPermitted`] when neither the identity and
/// capability check nor the privileged override permits access.
pub fn check_read_fs_creds_access(caller: &Thread, target: &Thread) -> KResult<()> {
    if Arc::ptr_eq(caller.process(), target.process()) {
        return Ok(());
    }

    check_cross_process_access(caller, target, PtraceAccessMode::FsCreds)
}

/// Checks Linux `PTRACE_MODE_ATTACH_REALCREDS` semantics for attaching to
/// another process, as `pidfd_getfd(2)` requires.
///
/// In addition to the identity and capability check, a target that is not
/// dumpable (`PR_SET_DUMPABLE, 0`, a secure exec, or a credential transition)
/// requires `CAP_SYS_PTRACE` in its user namespace, as in Linux
/// `ptrace_may_access()`.
///
/// # Errors
///
/// Returns [`KError::OperationNotPermitted`] when neither the identity and
/// capability check nor the privileged override permits access.
pub fn check_attach_real_creds_access(caller: &Thread, target: &Thread) -> KResult<()> {
    if Arc::ptr_eq(caller.process(), target.process()) {
        return Ok(());
    }

    check_cross_process_access(caller, target, PtraceAccessMode::Attach)
}

/// Applies the cross-thread-group access protocol shared by every ptrace mode.
///
/// Linux `ptrace_may_access()` tests dumpability before the identity and
/// capability subset rules, so a non-dumpable target is only reachable with
/// `CAP_SYS_PTRACE` over its user namespace.
fn check_cross_process_access(
    caller: &Thread,
    target: &Thread,
    mode: PtraceAccessMode,
) -> KResult<()> {
    let caller_cred = caller.real_cred();
    let target_cred = target.real_cred();
    if target
        .process()
        .dumpable()
        .unwrap_or(crate::DUMPABLE_DISABLED)
        != crate::DUMPABLE_USER
        && !caller_cred.has_cap_in(target_cred.user_ns(), CAP_SYS_PTRACE)
    {
        return Err(KError::OperationNotPermitted);
    }
    check_cross_process_read_access(&caller_cred, &target_cred, mode)
}

/// Identity and capability-subset layer of the access protocol.
fn check_cross_process_read_access(
    caller: &Cred,
    target: &Cred,
    mode: PtraceAccessMode,
) -> KResult<()> {
    if caller.can_read_ptrace(target, mode) {
        Ok(())
    } else {
        Err(KError::OperationNotPermitted)
    }
}

/// Releases a traced thread parked in a ptrace-stop so it runs again.
///
/// `syscall` selects whether the released thread keeps raising syscall
/// entry/exit stops; `signal` is the signal delivered on release (zero for
/// none). The caller must already have established that it is the thread's
/// tracer.
///
/// # Errors
///
/// Returns [`KError::NoSuchProcess`] when the thread is not traced or is not
/// currently parked in a ptrace-stop, so there is nothing to release.
pub fn resume(task: &KtaskRef, syscall: bool, signal: i32) -> KResult<()> {
    let thread = task.as_thread();
    if !thread.ptrace().is_ptraced() || !thread.ptrace().in_stop() {
        return Err(KError::NoSuchProcess);
    }
    thread
        .process()
        .resume_ptrace_stop(task, thread, syscall, signal);
    Ok(())
}

/// Detaches a tracer from a traced thread, clearing its tracing state and
/// releasing any ptrace-stop it is parked in.
///
/// A running thread simply stops being traced; a parked one is released with
/// `signal` delivered (zero for none) and without further syscall stops. The
/// caller must already have established that it is the thread's tracer.
///
/// # Errors
///
/// Returns [`KError::NoSuchProcess`] when the thread is not traced.
pub fn detach(task: &KtaskRef, signal: i32) -> KResult<()> {
    let thread = task.as_thread();
    if !thread.ptrace().is_ptraced() {
        return Err(KError::NoSuchProcess);
    }
    thread.ptrace().set_ptraced(false);
    thread.ptrace().set_syscall_trace(false);
    if thread.ptrace().in_stop() {
        thread
            .process()
            .resume_ptrace_stop(task, thread, false, signal);
    }
    // Drop the process-level wait-parent relationship and the tracer's tracee
    // link so the tracee returns to reporting stops and exits to its real
    // parent. Resume above already released any parked tracer-stop.
    unlink(thread.process());
    Ok(())
}

unittest::path_mod_test!(tests, "../ut-tests/ptrace.rs");
