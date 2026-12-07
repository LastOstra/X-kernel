// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use crate::{ClockId, TimeSpan, TimeSpec};

/// The pair of clock offsets owned by one time namespace.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TimeNamespaceOffsets {
    /// Offset added to `CLOCK_MONOTONIC` (and its coarse/raw variants).
    pub monotonic: TimeSpec,
    /// Offset added to `CLOCK_BOOTTIME`.
    pub boottime: TimeSpec,
}

impl TimeNamespaceOffsets {
    /// Translates an absolute monotonic or boottime deadline to its global clock.
    /// Deadlines outside the representable span are clamped to its bounds.
    pub fn to_host(self, clock: ClockId, deadline: TimeSpan) -> TimeSpan {
        let offset = match clock {
            ClockId::Monotonic => self.monotonic,
            ClockId::Boottime => self.boottime,
            _ => return deadline,
        };
        // The input span and signed offset both fit in i128 nanoseconds.
        let nanos = deadline.as_nanos() as i128 - offset.as_nanos();
        TimeSpan::try_from_nanos(nanos.max(0) as u128).unwrap_or(TimeSpan::MAX)
    }
}
