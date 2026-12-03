// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Convert a single host's cumulative, monotonic-excluded sleep reports to clock updates.

use khal::time::monotonic_time;
use kspin::SpinNoIrq;
use ktime_types::{MonotonicInstant, TimeSpan};

use crate::{SleepTimeError, TIMEKEEPER, Timekeeper, commit_sleep_update};

/// An invalid or ambiguous cumulative sleep report.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostSleepError {
    /// The host counter decreased. A delayed sample cannot lower the cursor.
    CounterRegressed,
    /// An independent source committed sleep since the last sample. Its overlap
    /// with this cumulative report is unknown; start a new reporting epoch.
    OverlappingSource,
    /// The current timekeeper cannot accept this delta. The cursor is retained.
    Timekeeper(SleepTimeError),
}

struct Cursor {
    total_ns: u64,
    accounted_sleep: TimeSpan,
}

impl Cursor {
    fn apply(
        &mut self,
        keeper: &mut Timekeeper,
        total_ns: u64,
        mono: MonotonicInstant,
    ) -> Result<bool, HostSleepError> {
        let delta = total_ns
            .checked_sub(self.total_ns)
            .ok_or(HostSleepError::CounterRegressed)?;
        if self.accounted_sleep != keeper.sleep_time {
            // A simultaneous guest PM/RTC measurement may already include this host
            // interval. The ABI has no interval identity for reconciling two sources.
            self.total_ns = total_ns;
            self.accounted_sleep = keeper.sleep_time;
            if delta != 0 {
                return Err(HostSleepError::OverlappingSource);
            }
        }
        if delta == 0 {
            return Ok(false);
        }
        keeper
            .inject_sleeptime(TimeSpan::from_nanos(delta), mono)
            .map_err(HostSleepError::Timekeeper)?;
        self.total_ns = total_ns;
        self.accounted_sleep = keeper.sleep_time;
        Ok(true)
    }
}

/// One continuous host reporting epoch. The binding owner must select a single
/// authoritative host source whose counter measures time excluded from MONOTONIC.
pub struct HostSleepCounter(SpinNoIrq<Cursor>);

impl HostSleepCounter {
    /// Adopt the counter sampled before activating the source. A rebind starts
    /// at the device's current count, preserving sleep already accounted.
    pub fn new(baseline_ns: u64) -> Self {
        Self(SpinNoIrq::new(Cursor {
            total_ns: baseline_ns,
            accounted_sleep: TIMEKEEPER.read().sleep_time,
        }))
    }

    /// Apply a cumulative report once under the same writer lock as clock
    /// publication. Wakers run after both the writer and cursor locks are released.
    pub fn update(&self, total_ns: u64) -> Result<(), HostSleepError> {
        commit_sleep_update(|keeper| self.0.lock().apply(keeper, total_ns, monotonic_time()))
    }
}

unittest::path_mod_test!(tests, "../ut-tests/host_sleep.rs");
