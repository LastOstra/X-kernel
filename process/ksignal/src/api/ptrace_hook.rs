// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Signal-delivery ptrace hook.
//!
//! A thread that is being traced must report every signal it is about to
//! receive to its tracer, and let the tracer cancel or replace it, before any
//! disposition is applied. The decision needs execution context the signal
//! manager does not own, so it is delegated to a hook installed by the layer
//! that knows about tracing. The hook runs outside the signal lock so it may
//! park the thread in a tracer stop.

use kspin::{SpinNoIrq, static_lock};

use crate::{SignalInfo, Signo};

/// The tracer's decision for a signal about to be delivered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PtraceSignalAction {
    /// Deliver the signal with its original disposition.
    Deliver,
    /// The tracer consumed the signal; drop it and scan for the next.
    Suppress,
    /// The tracer replaced the signal number; re-derive its disposition.
    Inject { signo: Signo },
}

type HookFn = fn(Signo, &SignalInfo) -> PtraceSignalAction;

static_lock! {
    static HOOK: SpinNoIrq<Option<HookFn>> = SpinNoIrq::new(None);
}

/// Installs the signal-delivery ptrace hook. A second call replaces the hook.
pub fn register_ptrace_signal_hook(hook: HookFn) {
    *HOOK.lock() = Some(hook);
}

/// Removes the signal-delivery ptrace hook.
pub fn unregister_ptrace_signal_hook() {
    *HOOK.lock() = None;
}

/// Asks the installed hook how to treat `signo` for the current thread,
/// defaulting to [`PtraceSignalAction::Deliver`] when no hook is registered.
pub(crate) fn ptrace_signal(signo: Signo, info: &SignalInfo) -> PtraceSignalAction {
    // Snapshot the hook under the registration lock, then invoke it with no
    // lock held. The hook parks the thread in a tracer stop, which is only
    // legal in a sleepable context carrying the scheduler's single preempt
    // guard; running it inside this lock's no-preempt section would nest a
    // second guard and trip the park handshake.
    let hook = *HOOK.lock();
    hook.map_or(PtraceSignalAction::Deliver, |hook| hook(signo, info))
}
