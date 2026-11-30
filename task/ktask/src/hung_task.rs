// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Scanner-side progress samples for uninterruptible tasks.

use core::sync::atomic::Ordering;

use ktime_types::TimeSpan;

use crate::{KtaskRef, TaskInner, TaskState};

#[derive(Default)]
pub(crate) struct WaitRecord {
    last_switch_count: u64,
    last_progress_ns: u64,
}

impl WaitRecord {
    fn sample(&mut self, switches: u64, now_ns: u64, threshold: TimeSpan) -> Option<TimeSpan> {
        if switches == 0 || threshold.is_zero() {
            return None;
        }
        if self.last_switch_count != switches {
            self.last_switch_count = switches;
            self.last_progress_ns = now_ns;
            return None;
        }
        let elapsed = TimeSpan::from_nanos(now_ns.checked_sub(self.last_progress_ns)?);
        (elapsed >= threshold).then_some(elapsed)
    }
}

/// A sampled stall. A concurrent wake can end it before diagnostics finish.
pub struct HungTask<'a> {
    task: &'a KtaskRef,
    switches: u64,
    /// Time since the scanner last observed scheduling progress.
    pub elapsed: TimeSpan,
    /// Opaque address from the task's lock-wait diagnostics, if available.
    pub lock_address: Option<usize>,
}

impl HungTask<'_> {
    /// Task retained by the scanner for the duration of this visit.
    pub fn task(&self) -> &TaskInner {
        self.task
    }

    /// Captures the same blocked episode if its saved kernel stack is stable.
    pub fn stack(&self) -> Option<backtrace::Backtrace> {
        crate::run_queue::blocked_task_stack(self.task, self.switches)
    }

    /// Visits one task whose held-lock snapshot contains this wait address.
    /// The address is compared as an identifier and never dereferenced.
    pub fn visit_possible_holder(&self, mut visit: impl FnMut(&KtaskRef)) {
        let Some(lock) = self.lock_address else {
            return;
        };
        let mut found = false;
        kcpu_id_map::for_each_present_logical_cpu(|_, shard, _| {
            if !found {
                crate::task_registry::visit_while(shard, |candidate| {
                    if !KtaskRef::ptr_eq(self.task, &candidate)
                        && candidate.held_locks_snapshot().contains(&lock)
                    {
                        found = true;
                        visit(&candidate);
                    }
                    !found
                });
            }
        });
    }
}

/// Copies a blocked task's saved kernel stack, or returns none if it can run.
pub fn saved_blocked_stack(task: &KtaskRef) -> Option<backtrace::Backtrace> {
    let switches = task.hung_switch_count.load(Ordering::Acquire);
    crate::run_queue::blocked_task_stack(task, switches)
}

static SUSPENDED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Pauses scanning for the system-suspend freeze interval.
pub fn set_suspended(suspended: bool) {
    SUSPENDED.store(suspended, Ordering::Release);
}

/// Returns whether system suspend has paused scanning.
pub fn is_suspended() -> bool {
    SUSPENDED.load(Ordering::Acquire)
}

/// Visits registered tasks. The callback must not sleep on scheduler locks.
pub fn visit_tracked(mut visit: impl FnMut(&KtaskRef)) {
    kcpu_id_map::for_each_present_logical_cpu(|_, shard, _| {
        crate::task_registry::for_each_tracked_task(shard, |task| visit(&task));
        crate::yield_now();
    });
}

fn observe(task: &KtaskRef, now_ns: u64, threshold: TimeSpan) -> Option<HungTask<'_>> {
    if task.state() != TaskState::Blocked {
        return None;
    }
    #[cfg(feature = "smp")]
    if task.on_cpu() {
        return None;
    }
    let switches = task.hung_switch_count.load(Ordering::Acquire);
    let lock = task.waiting_lock();
    if task.state() != TaskState::Blocked
        || switches != task.hung_switch_count.load(Ordering::Acquire)
    {
        return None;
    }
    let elapsed = task.hung_wait.lock().sample(switches, now_ns, threshold)?;
    Some(HungTask {
        task,
        switches,
        elapsed,
        lock_address: (lock != 0).then_some(lock),
    })
}

/// Scans up to `max_tasks` registered tasks from sleepable context.
/// The first observation of a switch count establishes the baseline. Later
/// scans can report the same task until it resumes. Callbacks run unlocked.
pub fn visit_overdue(threshold: TimeSpan, max_tasks: usize, mut visit: impl FnMut(HungTask<'_>)) {
    let mut remaining = max_tasks;
    kcpu_id_map::for_each_present_logical_cpu(|_, shard, _| {
        if remaining == 0 {
            return;
        }
        let now_ns = khal::time::monotonic_time_nanos();
        crate::task_registry::visit_while(shard, |task| {
            remaining -= 1;
            if let Some(hung) = observe(&task, now_ns, threshold) {
                visit(hung);
            }
            remaining != 0
        });
        crate::yield_now();
    });
}

unittest::path_mod_test!(tests, "../ut-tests/hung_task.rs");
