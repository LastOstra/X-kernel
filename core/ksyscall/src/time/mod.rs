// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Time-related syscall adapters.

use kerrno::KResult;
use ktime_types::{ClockId, TimeSpan, TimeSpec};

mod clock_id;
mod itimer;
mod posix_timer;
mod queries;
mod sleep;
mod timerfd;

pub(crate) use self::{itimer::*, posix_timer::*, queries::*, sleep::*, timerfd::*};

/// Converts an absolute ABI deadline on the caller's clock to the global timer
/// domain. Relative timeouts, timer intervals and stored restart deadlines are
/// already independent of the reader's namespace.
pub(crate) fn host_deadline(clock: ClockId, deadline: TimeSpan) -> KResult<TimeSpan> {
    let offset = match clock {
        ClockId::Monotonic => kprocess::current_user_process()
            .nsproxy()?
            .time_ns()
            .monotonic_offset(),
        ClockId::Boottime => kprocess::current_user_process()
            .nsproxy()?
            .time_ns()
            .boottime_offset(),
        _ => return Ok(deadline),
    };
    Ok(subtract_offset(deadline, offset))
}

fn subtract_offset(deadline: TimeSpan, offset: TimeSpec) -> TimeSpan {
    // Both operands, including TimeSpan::MAX, fit in i128 nanoseconds.
    let nanos = deadline.as_nanos() as i128 - offset.as_nanos();
    TimeSpan::try_from_nanos(nanos.max(0) as u128).unwrap_or(TimeSpan::MAX)
}

unittest::path_mod_test!(
    tests_absolute_timens,
    "../../ut-tests/time/absolute_timens.rs"
);
