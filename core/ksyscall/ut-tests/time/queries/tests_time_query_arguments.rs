// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use kerrno::{KError, KResult};
use ktime_types::NANOS_PER_SEC;
use linux_raw_sys::general::{
    CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME,
    CLOCK_REALTIME_COARSE, CLOCK_THREAD_CPUTIME_ID, timespec,
};
use posix_types::{UserConstPtr, UserPtr};
use unittest::{assert, assert_eq, def_test};
use unittest_support::TestUserValue;

/// Reads `clock` through the query adapter, in nanoseconds.
fn clock_nanos(clock: i32, output: &TestUserValue<timespec>) -> KResult<i64> {
    super::sys_clock_gettime(clock, UserPtr::from(output.as_user_ptr()))?;
    let value = output.read();
    Ok(value.tv_sec * NANOS_PER_SEC as i64 + value.tv_nsec)
}

#[def_test]
fn gettimeofday_accepts_null_timeval() {
    assert_eq!(super::sys_gettimeofday(UserPtr::default()), Ok(0));
}

#[def_test(user)]
fn scheduler_cpu_clock_resolution_is_one_nanosecond() {
    let output = TestUserValue::from_value(timespec { tv_sec: 0, tv_nsec: 0 }).unwrap();
    for clock in [CLOCK_PROCESS_CPUTIME_ID as i32, CLOCK_THREAD_CPUTIME_ID as i32] {
        assert_eq!(super::sys_clock_getres(clock, UserPtr::from(output.as_user_ptr())), Ok(0));
        let resolution = output.read();
        assert_eq!(resolution.tv_sec, 0);
        assert_eq!(resolution.tv_nsec, 1);
    }
}

#[def_test(user)]
fn coarse_clock_resolution_is_the_kernel_tick() {
    let output = TestUserValue::from_value(timespec { tv_sec: 0, tv_nsec: 0 }).unwrap();
    for clock in [CLOCK_REALTIME_COARSE as i32, CLOCK_MONOTONIC_COARSE as i32] {
        assert_eq!(
            super::sys_clock_getres(clock, UserPtr::from(output.as_user_ptr())),
            Ok(0)
        );
        let resolution = output.read();
        assert_eq!(resolution.tv_sec, 0);
        assert_eq!(resolution.tv_nsec, ktime::TICK_NS as i64);
    }
}

#[def_test(user, serial)]
fn coarse_clock_values_step_on_the_tick_their_resolution_reports() {
    // The resolution a coarse clock reports has to be the interval its values
    // move on. Once the unquantized clock of the same pair has advanced by two
    // ticks, the coarse reading must have moved by a whole number of ticks; a
    // full-precision value in its place fails here whatever the elapsed time.
    let tick_ns = ktime::TICK_NS as i64;
    let output = TestUserValue::from_value(timespec { tv_sec: 0, tv_nsec: 0 }).unwrap();
    let one_tick = TestUserValue::from_value(timespec {
        tv_sec: 0,
        tv_nsec: tick_ns,
    })
    .unwrap();
    for (coarse, fine) in [
        (CLOCK_REALTIME_COARSE as i32, CLOCK_REALTIME as i32),
        (CLOCK_MONOTONIC_COARSE as i32, CLOCK_MONOTONIC as i32),
    ] {
        let first = clock_nanos(coarse, &output).unwrap();
        let start = clock_nanos(fine, &output).unwrap();
        let mut elapsed = 0;
        for _ in 0..16 {
            elapsed = clock_nanos(fine, &output).unwrap() - start;
            if elapsed >= 2 * tick_ns {
                break;
            }
            // A short sleep only has to advance the clock; an early return on a
            // pending interrupt is retried within the bound above.
            let _ = crate::time::sleep::sys_nanosleep(
                UserConstPtr::from(UserPtr::from(one_tick.as_user_ptr())),
                UserPtr::default(),
            );
        }
        assert!(
            elapsed >= 2 * tick_ns,
            "clock {fine} did not advance two ticks"
        );
        let second = clock_nanos(coarse, &output).unwrap();
        assert!(
            second > first,
            "coarse clock {coarse} stood still across two ticks"
        );
        assert_eq!((second - first) % tick_ns, 0);
    }
}

/// PROF/VIRT advance only per tick, so their resolution is the tick period;
/// SCHED alone reads the scheduler's cycle-counter runtime and reports 1 ns.
/// The resolution follows the decoded kind, not the process/thread scope: the
/// FD-encoded kinds carry PROF/VIRT/SCHED in their low bits, while the named
/// PROCESS/THREAD clocks are SCHED.
#[def_test(user, serial)]
fn cpu_clock_resolution_follows_the_kind_not_the_scope() {
    let output = TestUserValue::from_value(timespec { tv_sec: 0, tv_nsec: 0 }).unwrap();
    let getres = |clock: i32| -> i64 {
        super::sys_clock_getres(clock, UserPtr::from(output.as_user_ptr())).unwrap();
        output.read().tv_nsec
    };
    // PROF (-8 process / -4 thread) and VIRT (-7 / -3) resolve to the tick.
    for clock in [-8, -4, -7, -3] {
        assert_eq!(getres(clock), ktime::TICK_NS as i64);
    }
    // SCHED (-6 / -2) and the named SCHED clocks report 1 ns.
    for clock in [-6, -2, CLOCK_PROCESS_CPUTIME_ID as i32, CLOCK_THREAD_CPUTIME_ID as i32] {
        assert_eq!(getres(clock), 1);
    }
}

#[def_test(user, serial)]
fn clock_settime_rejects_query_only_clocks_before_reading_time() {
    // Address 1 is outside the valid user range. Prove BadAddress from
    // access validation; this does not exercise a page fault during copying.
    let invalid = UserConstPtr::<timespec>::from(1usize);
    assert!(matches!(
        invalid.read_vm().map_err(KError::from),
        Err(KError::BadAddress)
    ));
    for clock in [CLOCK_REALTIME_COARSE, CLOCK_MONOTONIC] {
        assert_eq!(
            super::sys_clock_settime(clock as _, invalid),
            Err(KError::InvalidInput)
        );
        assert_eq!(
            super::sys_clock_settime(clock as _, UserConstPtr::default()),
            Err(KError::InvalidInput)
        );
    }
}
