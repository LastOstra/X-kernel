// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Per-thread ptrace state.
//!
//! A traced thread carries the flags that decide whether it stops for its
//! tracer, the payload of the stop it is currently parked in, and the address
//! of the live user register frame the tracer may inspect while the thread is
//! stopped. The flags move as one word so a reader never sees a tracing mode
//! that disagrees with the stop state it implies.

use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use ksignal::SignalInfo;
use kspin::SpinNoIrq;

/// `PT_PTRACED`: this thread has a tracer and stops for it.
const PT_PTRACED: u32 = 1 << 0;
/// `PT_TRACESYSGOOD`: syscall stops report `SIGTRAP | 0x80` so a tracer can tell
/// them apart from a genuine `SIGTRAP`.
const PT_TRACESYSGOOD: u32 = 1 << 1;
/// Working syscall-trace flag: while set, every syscall entry and exit raises a
/// tracer stop. Cleared by a plain continue, set by a syscall continue.
const PT_SYSCALL_TRACE: u32 = 1 << 2;
/// The thread is parked in a ptrace-stop awaiting its tracer's resume.
const PT_IN_STOP: u32 = 1 << 3;

/// Tracing flags, stop payload, and the published register frame of one thread.
#[derive(Default)]
pub struct PtraceContext {
    flags: AtomicU32,
    /// The signal payload of the stop the thread is parked in, for the tracer
    /// to read back. Cleared when the stop is resumed.
    last_siginfo: SpinNoIrq<Option<SignalInfo>>,
    /// Address of the thread's live [`UserContext`](khal::uspace::UserContext)
    /// while it runs the user-return loop, or zero when none is published. The
    /// frame is stable while the thread is parked in a stop, which is the only
    /// time a tracer reads it.
    published_regs: AtomicUsize,
}

impl PtraceContext {
    /// Creates an untraced context.
    pub fn new() -> Self {
        Self::default()
    }

    fn set_flag(&self, bit: u32, on: bool) {
        if on {
            self.flags.fetch_or(bit, Ordering::AcqRel);
        } else {
            self.flags.fetch_and(!bit, Ordering::AcqRel);
        }
    }

    /// Whether this thread has a tracer.
    pub fn is_ptraced(&self) -> bool {
        self.flags.load(Ordering::Acquire) & PT_PTRACED != 0
    }

    /// Marks the thread traced (or untraced on detach).
    pub fn set_ptraced(&self, on: bool) {
        self.set_flag(PT_PTRACED, on);
    }

    /// Whether syscall stops carry the `0x80` marker.
    pub fn trace_sysgood(&self) -> bool {
        self.flags.load(Ordering::Acquire) & PT_TRACESYSGOOD != 0
    }

    /// Sets the syscall-stop marker option.
    pub fn set_trace_sysgood(&self, on: bool) {
        self.set_flag(PT_TRACESYSGOOD, on);
    }

    /// Whether syscall entry/exit currently raises a tracer stop.
    pub fn syscall_tracing(&self) -> bool {
        self.flags.load(Ordering::Acquire) & PT_SYSCALL_TRACE != 0
    }

    /// Enables or disables syscall-entry/exit stops.
    pub fn set_syscall_trace(&self, on: bool) {
        self.set_flag(PT_SYSCALL_TRACE, on);
    }

    /// Whether the thread is parked in a ptrace-stop.
    pub fn in_stop(&self) -> bool {
        self.flags.load(Ordering::Acquire) & PT_IN_STOP != 0
    }

    /// Enters the parked-in-stop state.
    pub fn enter_stop(&self) {
        self.set_flag(PT_IN_STOP, true);
    }

    /// Leaves the parked-in-stop state, releasing the park predicate.
    pub fn leave_stop(&self) {
        self.set_flag(PT_IN_STOP, false);
    }

    /// Records the payload of the stop being entered.
    pub fn set_last_siginfo(&self, info: SignalInfo) {
        *self.last_siginfo.lock() = Some(info);
    }

    /// Returns a copy of the current stop payload, if any.
    pub fn last_siginfo(&self) -> Option<SignalInfo> {
        self.last_siginfo.lock().clone()
    }

    /// Clears the stop payload after the stop is resumed.
    pub fn clear_last_siginfo(&self) {
        *self.last_siginfo.lock() = None;
    }

    /// Publishes the address of the live user register frame.
    pub fn publish_regs(&self, addr: usize) {
        self.published_regs.store(addr, Ordering::Release);
    }

    /// Withdraws the published register frame.
    pub fn clear_regs(&self) {
        self.published_regs.store(0, Ordering::Release);
    }

    /// Returns the published register-frame address, or zero when none.
    pub fn published_regs(&self) -> usize {
        self.published_regs.load(Ordering::Acquire)
    }
}
