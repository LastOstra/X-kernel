// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Thread-group job-control stop state.
//!
//! A stop signal whose default action is `Stop` halts every member of the
//! thread group until `SIGCONT` resumes it. The decision to stop and the
//! decision to resume are group-wide, so they live on the process rather than
//! on the thread that happened to dequeue the signal: the stopping signal is
//! recorded once, every member parks against it, and a resume clears the one
//! record and reawakens all of them.

use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

/// Group-wide stop state shared by every thread of a process.
#[derive(Default)]
pub(crate) struct GroupStop {
    /// Whether the group is currently stopped. A resume only reawakens parked
    /// threads when this was actually set, so a stray `SIGCONT` on a running
    /// group is a no-op instead of a spurious wake.
    stopped: AtomicBool,
    /// The signal number that stopped the group, reported through a stopped
    /// child's wait status. Zero while the group is running.
    exit_code: AtomicI32,
    /// Whether the current stop still has to be reported to a waiting parent.
    /// Set when the stop begins and cleared once a waiter claims it (or the
    /// group resumes), so a `WUNTRACED` wait reports each stop exactly once
    /// rather than on every poll of a still-stopped child.
    report: AtomicBool,
}

impl GroupStop {
    /// Marks the group stopped by `signo`.
    ///
    /// Returns whether this call is the one that moved a running group into
    /// the stopped state, so the caller reports the stop to the parent exactly
    /// once even when several members dequeue the stop signal concurrently.
    pub(crate) fn begin(&self, signo: i32) -> bool {
        self.exit_code.store(signo, Ordering::Relaxed);
        let was_stopped = self.stopped.swap(true, Ordering::AcqRel);
        if !was_stopped {
            self.report.store(true, Ordering::Relaxed);
        }
        !was_stopped
    }

    /// Clears the stop, reporting whether the group was actually stopped.
    ///
    /// The exit code is only observed while [`Self::is_stopped`] holds, so it
    /// is safe to reset it after flipping the flag: no reader can see a
    /// stopped group with a stale code.
    pub(crate) fn end(&self) -> bool {
        let was_stopped = self.stopped.swap(false, Ordering::AcqRel);
        if was_stopped {
            self.report.store(false, Ordering::Relaxed);
            self.exit_code.store(0, Ordering::Relaxed);
        }
        was_stopped
    }

    /// Whether the group is currently stopped.
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Claims an as-yet-unreported stop, returning the stopping signal.
    ///
    /// Returns `None` when the group is running or the current stop was already
    /// reported, so repeated waits on a stable stopped child report it once.
    pub(crate) fn take_stop_report(&self) -> Option<i32> {
        if self.stopped.load(Ordering::Acquire) && self.report.swap(false, Ordering::AcqRel) {
            Some(self.exit_code.load(Ordering::Relaxed))
        } else {
            None
        }
    }
}
