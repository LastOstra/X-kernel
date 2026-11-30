// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Time query and setter syscall adapters.

use kerrno::{KError, KResult};
use khal::time::monotonic_time;
use ktime_types::{ClockId, CpuClockKind, SystemTime, TimeSpan, TimeSpec};
use linux_raw_sys::general::{__kernel_clockid_t, timespec, timeval, timezone};
use posix_types::{SystemTimeLike, TimeSpanLike, UserConstPtr, UserPtr};

use super::clock_id::{parse_clock_id, parse_query_clock_id};

/// Applies a time-namespace offset to a non-negative clock reading.
///
/// A negative offset may move the reading before the clock's origin, so the
/// result is a signed timestamp. Values outside the representable range fail
/// rather than wrapping.
fn offset_clock(span: TimeSpan, offset: TimeSpec) -> KResult<timespec> {
    offset
        .adjust_span(span)
        .map(timespec::from_system_time)
        .ok_or(KError::OutOfRange)
}

/// Returns the current time from the specified clock.
pub(crate) fn sys_clock_gettime(
    clock_id: __kernel_clockid_t,
    ts: UserPtr<timespec>,
) -> KResult<isize> {
    let clock = parse_query_clock_id(clock_id, true).ok_or_else(|| {
        warn!("Called sys_clock_gettime for unsupported clock {clock_id}");
        KError::InvalidInput
    })?;
    let time_ns = kprocess::current_user_process()
        .nsproxy()?
        .time_ns()
        .clone();
    let value = match clock {
        ClockId::Realtime => timespec::from_system_time(ktime::realtime()),
        ClockId::RealtimeCoarse => timespec::from_system_time(ktime::realtime_coarse()),
        ClockId::Boottime => offset_clock(
            ktime::boottime().span_since_origin(),
            time_ns.boottime_offset(),
        )?,
        ClockId::Monotonic | ClockId::MonotonicRaw => offset_clock(
            monotonic_time().span_since_origin(),
            time_ns.monotonic_offset(),
        )?,
        ClockId::MonotonicCoarse => offset_clock(
            ktime::monotonic_coarse().span_since_origin(),
            time_ns.monotonic_offset(),
        )?,
        ClockId::ProcessCpu(kind) => {
            timespec::from_time_span(kprocess::current_user_process().process_cpu_clock(kind))
        }
        ClockId::ThreadCpu(kind) => {
            timespec::from_time_span(kprocess::current_thread_cpu_clock(kind))
        }
    };
    ts.write_vm(value)?;
    Ok(0)
}

/// Returns the current wall-clock time of day.
pub(crate) fn sys_gettimeofday(ts: UserPtr<timeval>) -> KResult<isize> {
    if let Some(ts) = ts.check_non_null() {
        ts.write_vm(timeval::from_system_time(ktime::realtime()))?;
    }
    Ok(0)
}

/// Returns the current wall-clock time in seconds since the Unix epoch.
#[cfg(target_arch = "x86_64")]
pub(crate) fn sys_time(tloc: UserPtr<linux_raw_sys::general::__kernel_time_t>) -> KResult<isize> {
    let seconds = ktime::realtime_coarse_seconds() as linux_raw_sys::general::__kernel_time_t;
    if let Some(tloc) = tloc.check_non_null() {
        tloc.write_vm(seconds)?;
    }
    Ok(seconds as isize)
}

fn set_wall_time(value: SystemTime) -> KResult<isize> {
    if !kprocess::current_cred().has_cap(kcred::CAP_SYS_TIME) {
        return Err(KError::OperationNotPermitted);
    }
    // Range validation (the wall clock may not move before CLOCK_MONOTONIC,
    // plus an upper bound keeping the clock able to advance) is enforced
    // atomically inside the timekeeper under a single write lock.
    ktime::set_realtime_checked(value).map_err(|_| KError::InvalidInput)?;
    Ok(0)
}

/// Sets the wall clock from a `timeval` value.
pub(crate) fn sys_settimeofday(
    ts: UserConstPtr<timeval>,
    timezone: UserConstPtr<timezone>,
) -> KResult<isize> {
    // Setting the timezone is not supported; a non-NULL one is rejected.
    if timezone.check_non_null().is_some() {
        return Err(KError::InvalidInput);
    }
    // A NULL `tv` leaves the clock unchanged and needs no privilege check.
    let Some(ts) = ts.check_non_null() else {
        return Ok(0);
    };
    set_wall_time(ts.read_vm()?.try_into_system_time()?)
}

/// Sets `CLOCK_REALTIME` from a `timespec` value.
pub(crate) fn sys_clock_settime(
    clock_id: __kernel_clockid_t,
    ts: UserConstPtr<timespec>,
) -> KResult<isize> {
    // Coarse clocks are query-only, even though gettime accepts them.
    let clock = parse_clock_id(clock_id).ok_or(KError::InvalidInput)?;
    if clock != ClockId::Realtime {
        return Err(KError::InvalidInput);
    }
    let Some(ts) = ts.check_non_null() else {
        return Err(KError::BadAddress);
    };
    set_wall_time(ts.read_vm()?.try_into_system_time()?)
}

/// Returns the resolution of the specified clock.
pub(crate) fn sys_clock_getres(
    clock_id: __kernel_clockid_t,
    res: UserPtr<timespec>,
) -> KResult<isize> {
    let clock = parse_query_clock_id(clock_id, false).ok_or_else(|| {
        warn!("Called sys_clock_getres for unsupported clock {clock_id}");
        KError::InvalidInput
    })?;
    if let Some(res) = res.check_non_null() {
        let resolution = match clock {
            // Coarse clocks step on the kernel tick; report the same interval
            // the coarse values sample at.
            ClockId::RealtimeCoarse | ClockId::MonotonicCoarse => {
                TimeSpan::from_nanos(ktime::TICK_NS)
            }
            // PROF/VIRT advance only per tick, so their resolution is the tick
            // period; SCHED alone reads the scheduler's cycle-counter runtime
            // and reports 1 ns. Dispatch on the decoded kind, sharing
            // timekeeping's single `TICK_NS`.
            ClockId::ProcessCpu(kind) | ClockId::ThreadCpu(kind) => match kind {
                CpuClockKind::Sched => TimeSpan::from_nanos(1),
                CpuClockKind::Prof | CpuClockKind::Virt => TimeSpan::from_nanos(ktime::TICK_NS),
            },
            _ => TimeSpan::from_nanos(1),
        };
        res.write_vm(timespec::from_time_span(resolution))?;
    }
    Ok(0)
}

#[cfg(all(unittest, target_arch = "x86_64"))]
unittest::path_mod_test!(tests, "../../ut-tests/time/queries/tests.rs");

unittest::path_mod_test!(
    tests_time_query_arguments,
    "../../ut-tests/time/queries/tests_time_query_arguments.rs"
);
