// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Unclaimed-event sampling and consecutive-unclaimed storm protection.

/// Consecutive unclaimed interrupts tolerated on one line before it is masked.
///
/// Successful service breaks the streak so isolated unclaimed events cannot
/// mask a line that is still making progress.
pub(super) const UNCLAIMED_LIMIT: u64 = 100_000;

/// Diagnostic and protection counters serialized by the descriptor's owner.
///
/// Handled dispatches reset only the consecutive count. Sampling spans the
/// descriptor's lifetime so alternating handled and unhandled dispatches do
/// not restart the initial report burst.
pub(super) struct UnhandledIrqState {
    count: u64,
    consecutive: u64,
    suppressed: u64,
}

/// An owned summary that can be logged after releasing the IRQ state lock.
pub(super) struct UnhandledIrqReport {
    pub(super) count: u64,
    pub(super) consecutive: u64,
    pub(super) suppressed: u64,
    /// The streak reached another [`UNCLAIMED_LIMIT`] boundary.
    pub(super) mask: bool,
}

impl UnhandledIrqState {
    pub(super) const fn new() -> Self {
        Self {
            count: 0,
            consecutive: 0,
            suppressed: 0,
        }
    }

    /// Records one fully unclaimed dispatch and optionally schedules a report.
    ///
    /// Reports occur at lifetime counts 1, 2, 4, ..., once at saturation, and
    /// whenever the consecutive streak requests masking. Saturated counts are
    /// lower bounds and never restart the initial report burst.
    pub(super) fn record(&mut self) -> Option<UnhandledIrqReport> {
        let previous = self.count;
        self.count = self.count.saturating_add(1);
        let previous_consecutive = self.consecutive;
        self.consecutive = self.consecutive.saturating_add(1);
        let mask = self.consecutive != previous_consecutive
            && self.consecutive.is_multiple_of(UNCLAIMED_LIMIT);
        if mask
            || (self.count != previous && (self.count.is_power_of_two() || self.count == u64::MAX))
        {
            let report = UnhandledIrqReport {
                count: self.count,
                consecutive: self.consecutive,
                suppressed: self.suppressed,
                mask,
            };
            self.suppressed = 0;
            Some(report)
        } else {
            self.suppressed = self.suppressed.saturating_add(1);
            None
        }
    }

    /// Clears storm protection after successful service, retaining log sampling.
    pub(super) fn reset_streak(&mut self) {
        self.consecutive = 0;
    }

    /// Copies the lifetime unhandled total and current consecutive streak.
    ///
    /// This is only the diagnostic subset, not a full state snapshot; keeping
    /// the narrow name avoids implying ownership of `UnhandledIrqState`.
    pub(super) const fn diagnostic_counts(&self) -> (u64, u64) {
        (self.count, self.consecutive)
    }

    #[cfg(unittest)]
    pub(super) const fn counts_for_tests(&self) -> (u64, u64, u64) {
        (self.count, self.consecutive, self.suppressed)
    }

    #[cfg(unittest)]
    pub(super) fn seed_for_tests(&mut self, count: u64, suppressed: u64) {
        self.count = count;
        self.consecutive = count;
        self.suppressed = suppressed;
    }

    #[cfg(unittest)]
    pub(super) fn seed_spurious_for_tests(&mut self, unhandled: u64, streak: u64) {
        self.count = unhandled;
        self.consecutive = streak;
        self.suppressed = 0;
    }
}

#[cfg(all(test, not(unittest)))]
#[path = "../../tests/host/unhandled.rs"]
mod unhandled_unittest;

#[cfg(unittest)]
unittest::path_mod_test!(unhandled_unittest, "../../ut-tests/unhandled_unittest.rs");
