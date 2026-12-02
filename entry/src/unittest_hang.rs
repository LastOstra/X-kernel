// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Stuck-test diagnostics for the unittest entry.
//!
//! A test that never returns leaves the guest silent until the CI wrapper kills
//! QEMU, so the log names the test but never the reason. The existing watchdogs
//! do not fill that gap: soft and hard lockup detection need a CPU that stopped
//! scheduling or stopped taking timer IRQs, and the mutex-deadlock check only
//! sees waits that record a lock address. A test task spinning in a retry loop,
//! or parked on a wait queue whose notification was lost, stays invisible.
//!
//! This module covers the serial phase, where one stuck test stops all test
//! output. The runner publishes which descriptor it is executing, and the
//! watchdog dumps every task's backtrace once that test overruns
//! [`STUCK_THRESHOLD`], repeating every [`REDUMP_INTERVAL`]. Repeated dumps
//! separate a spinning task from a permanently parked one: only the former
//! changes its stack. Resolve the raw addresses against the matching
//! `kernel.debug.elf` with `make symbolize LOG=<console log>`.
//!
//! Backtrace collection needs the resolved `KFEAT_SNAPSHOT`; without it only
//! the `UNITTEST_STUCK` marker line is printed.
//!
//! The parallel phase is out of scope: its workers keep printing results, so an
//! overrun there is already attributable to the descriptors whose `START` line
//! has no matching `RESULT`.

use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};

use ktime_types::{MonotonicInstant, TimeSpan};
use unittest::TestDescriptor;

/// A test that has not finished within this window is treated as stuck.
///
/// Serial tests average well under a second, so this leaves orders of
/// magnitude of headroom over the slowest legitimate case.
const STUCK_THRESHOLD: TimeSpan = TimeSpan::from_secs(60);

/// Interval at which a test that stays stuck is dumped again.
const REDUMP_INTERVAL: TimeSpan = TimeSpan::from_secs(60);

/// Watchdog polling period. It also bounds how much earlier the watchdog
/// starts counting than the runner did.
const POLL_INTERVAL: TimeSpan = TimeSpan::from_secs(1);

/// Published while no test is running.
const IDLE: usize = usize::MAX;

/// Watchdog state for the test seen on the previous poll.
#[derive(Clone, Copy)]
struct Observation {
    /// Index of the running test in [`StuckTestWatch::tests`].
    index: usize,
    /// First poll that observed [`Self::index`] running.
    since: MonotonicInstant,
    /// Last dump for [`Self::index`], once one has been printed.
    reported_at: Option<MonotonicInstant>,
}

impl Observation {
    fn is_redump_due(&self, now: MonotonicInstant) -> bool {
        self.reported_at
            .is_none_or(|reported_at| now.saturating_duration_since(reported_at) >= REDUMP_INTERVAL)
    }
}

/// Serial-test progress shared between the test runner and its watchdog task.
pub(crate) struct StuckTestWatch {
    /// Descriptors the watched runner executes, indexed by [`Self::current`].
    tests: Arc<[TestDescriptor]>,
    /// Index of the running test in [`Self::tests`], or [`IDLE`].
    ///
    /// This is the only state the two tasks share, so it cannot tear against a
    /// start timestamp: the watchdog derives elapsed time from its own polls.
    /// The descriptors are immutable for the kernel lifetime, so the index
    /// alone identifies the running test. `Release` on publication pairs with
    /// the watchdog's `Acquire` load, which therefore never observes an index
    /// the runner has not started yet.
    current: AtomicUsize,
}

impl StuckTestWatch {
    /// Starts the watchdog task for `tests` and returns the shared handle.
    ///
    /// The watchdog runs until the guest stops, so the handle outlives the
    /// serial phase it reports on.
    pub(crate) fn start(tests: Vec<TestDescriptor>) -> Arc<Self> {
        let watch = Arc::new(Self {
            tests: Arc::from(tests),
            current: AtomicUsize::new(IDLE),
        });
        ktask::spawn({
            let watch = Arc::clone(&watch);
            move || watch.poll_for_stuck_tests()
        });
        watch
    }

    /// Descriptors the watched runner executes, in execution order.
    pub(crate) fn tests(&self) -> &[TestDescriptor] {
        &self.tests
    }

    /// Publishes that the runner started `tests[index]`.
    pub(crate) fn enter(&self, index: usize) {
        self.current.store(index, Ordering::Release);
    }

    /// Publishes that the runner stopped executing a test.
    pub(crate) fn leave(&self) {
        self.current.store(IDLE, Ordering::Release);
    }

    fn poll_for_stuck_tests(self: &Arc<Self>) {
        let mut observed: Option<Observation> = None;
        loop {
            ktask::sleep(POLL_INTERVAL);
            observed = self.poll_once(observed);
        }
    }

    /// Advances the watchdog by one poll and returns the state to carry forward.
    fn poll_once(&self, observed: Option<Observation>) -> Option<Observation> {
        let index = self.current.load(Ordering::Acquire);
        if index == IDLE {
            return None;
        }

        let now = khal::time::monotonic_time();
        // Counting starts at the first poll that sees this test, so the
        // reported elapsed time exceeds the real one by at most one poll
        // interval, which is noise against `STUCK_THRESHOLD`.
        let mut current = observed
            .filter(|previous| previous.index == index)
            .unwrap_or(Observation {
                index,
                since: now,
                reported_at: None,
            });

        let elapsed = now.saturating_duration_since(current.since);
        if elapsed < STUCK_THRESHOLD || !current.is_redump_due(now) {
            return Some(current);
        }

        current.reported_at = Some(now);
        self.report(index, elapsed);
        Some(current)
    }

    /// Names the stuck test and dumps every task's backtrace.
    fn report(&self, index: usize, elapsed: TimeSpan) {
        // The index comes from this module's own publication, so a miss means a
        // watchdog defect; skip the dump rather than panic on a diagnostic path.
        let Some(test) = self.tests.get(index) else {
            return;
        };
        unittest::ktest_println!(
            "=== UNITTEST_STUCK: {}::{} has not finished after {}s, dumping all task backtraces \
             ===",
            test.module,
            test.name,
            elapsed.as_secs()
        );
        ktask::trigger_task_snapshot("unittest stuck test");
    }
}
