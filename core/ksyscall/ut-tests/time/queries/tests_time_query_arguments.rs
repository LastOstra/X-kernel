// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use kerrno::{KError, KResult};
use ktime_types::NANOS_PER_SEC;
use linux_raw_sys::general::{
    CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME,
    CLOCK_REALTIME_COARSE, CLOCK_THREAD_CPUTIME_ID, timespec, timeval,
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
fn gettimeofday_accepts_two_null_outputs() {
    assert_eq!(
        super::sys_gettimeofday(UserPtr::default(), UserPtr::default()),
        Ok(0)
    );
}

#[def_test(user)]
fn gettimeofday_writes_the_kernel_timezone_without_a_timeval() {
    let tz = TestUserValue::from_value([123, 456]).unwrap();
    let tz_ptr = UserPtr::from(tz.as_user_ptr());
    assert_eq!(super::sys_gettimeofday(UserPtr::default(), tz_ptr), Ok(0));
    assert_eq!(tz.read(), [0, 0]);
}

#[def_test(user)]
fn gettimeofday_copies_timeval_before_timezone() {
    let mut tv = TestUserValue::from_value(timeval {
        tv_sec: 0,
        tv_usec: -1,
    })
    .unwrap();
    let mut tz = TestUserValue::from_value([123, 456]).unwrap();
    let tv_ptr = UserPtr::from(tv.as_user_ptr());
    let tz_ptr = UserPtr::from(tz.as_user_ptr());

    assert_eq!(super::sys_gettimeofday(tv_ptr, tz_ptr), Ok(0));
    assert!((0..1_000_000).contains(&tv.read().tv_usec));
    assert_eq!(tz.read(), [0, 0]);

    tz.write([123, 456]);
    assert_eq!(
        super::sys_gettimeofday(UserPtr::from(1usize), tz_ptr),
        Err(KError::BadAddress)
    );
    assert_eq!(tz.read(), [123, 456]);

    tv.write(timeval {
        tv_sec: 0,
        tv_usec: -1,
    });
    assert_eq!(
        super::sys_gettimeofday(tv_ptr, UserPtr::from(1usize)),
        Err(KError::BadAddress)
    );
    assert!((0..1_000_000).contains(&tv.read().tv_usec));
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
