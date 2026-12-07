// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;

use kerrno::LinuxError;
use kns::{NsFd, NsProxy, TimeNamespace, time::TimeNamespaceOffsets};
use ktime_types::{ClockId, TimeSpan, TimeSpec};
use linux_raw_sys::general::{
    CLOCK_BOOTTIME, CLOCK_MONOTONIC, FUTEX_PRIVATE_FLAG, FUTEX_WAIT_BITSET, SIGEV_NONE,
    TFD_NONBLOCK, TFD_TIMER_ABSTIME, TIMER_ABSTIME, itimerspec, timespec,
};
use posix_types::{SystemTimeLike, TimeSpanLike, UserConstPtr, UserPtr, k_sigevent};
use unittest::{TestResult, assert, assert_eq, def_test};
use unittest_support::TestUserValue;

use super::{
    sys_clock_gettime, sys_clock_nanosleep, sys_timer_create, sys_timer_delete, sys_timer_gettime,
    sys_timer_settime, sys_timerfd_create, sys_timerfd_settime,
};

struct PreviousNamespace(Arc<NsProxy>);

impl Drop for PreviousNamespace {
    fn drop(&mut self) {
        kprocess::current_user_process()
            .apply_setns(self.0.clone(), None, None)
            .unwrap();
    }
}

fn shift(monotonic: TimeSpec, boottime: TimeSpec) -> PreviousNamespace {
    let process = kprocess::current_user_process();
    let original = process.nsproxy().unwrap();
    let ns = TimeNamespace::with_offsets(TimeNamespaceOffsets {
        monotonic,
        boottime,
    });
    let changed = original.with_namespace(&NsFd::Time(Arc::new(ns))).unwrap();
    process.apply_setns(changed, None, None).unwrap();
    PreviousNamespace(original)
}

fn clock_now(clock: u32) -> TimeSpan {
    let ts = TestUserValue::from_value(timespec::from_time_span(TimeSpan::ZERO)).unwrap();
    sys_clock_gettime(clock as _, UserPtr::from(ts.as_user_ptr())).unwrap();
    ts.read().try_into_time_span().unwrap()
}

fn target(clock: u32, delay: TimeSpan) -> (TimeSpan, TestUserValue<timespec>) {
    let when = clock_now(clock).saturating_add(delay);
    (
        when,
        TestUserValue::from_value(timespec::from_time_span(when)).unwrap(),
    )
}

#[def_test(user, serial)]
fn nanosleep_expired_namespace_deadline_wins_over_pending_signal() {
    let _ns = shift(
        TimeSpec::from_parts(120, 0).unwrap(),
        TimeSpec::from_parts(60, 0).unwrap(),
    );
    for clock in [CLOCK_MONOTONIC, CLOCK_BOOTTIME] {
        let (_, ts) = target(clock, TimeSpan::ZERO);
        ktask::current().interrupt();
        let result = sys_clock_nanosleep(
            clock as _,
            TIMER_ABSTIME,
            UserConstPtr::from(ts.as_user_ptr().cast_const()),
            UserPtr::default(),
        );
        ktask::current().clear_interrupt();
        assert_eq!(result, Ok(0));
    }
}

#[def_test(user, serial)]
fn nanosleep_does_not_expire_early_with_negative_offsets() {
    // Called even on a fast boot so the namespaced input remains nonnegative.
    ktask::sleep_until(ktime_types::MonotonicInstant::from_span_since_origin(
        TimeSpan::from_secs(1),
    ));
    let _ns = shift(
        TimeSpec::from_parts(-1, 800_000_000).unwrap(),
        TimeSpec::from_parts(-1, 900_000_000).unwrap(),
    );
    for clock in [CLOCK_MONOTONIC, CLOCK_BOOTTIME] {
        let (when, ts) = target(clock, TimeSpan::from_millis(25));
        let result = sys_clock_nanosleep(
            clock as _,
            TIMER_ABSTIME,
            UserConstPtr::from(ts.as_user_ptr().cast_const()),
            UserPtr::default(),
        );
        assert_eq!(result, Ok(0));
        assert!(clock_now(clock) >= when);
    }
}

#[def_test(user, serial)]
fn monotonic_bitset_futex_expires_at_the_reader_deadline() {
    ktask::sleep_until(ktime_types::MonotonicInstant::from_span_since_origin(
        TimeSpan::from_secs(1),
    ));
    let _ns = shift(
        TimeSpec::from_parts(-1, 750_000_000).unwrap(),
        TimeSpec::ZERO,
    );
    let (when, ts) = target(CLOCK_MONOTONIC, TimeSpan::from_millis(25));
    let word = TestUserValue::<u32>::from_value(1).unwrap();
    let err = crate::sync::sys_futex(
        UserPtr::from(word.as_user_ptr()),
        FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG,
        1,
        ts.as_user_ptr() as usize,
        UserPtr::default(),
        u32::MAX,
    )
    .unwrap_err();
    assert_eq!(LinuxError::from(err), LinuxError::ETIMEDOUT);
    assert!(clock_now(CLOCK_MONOTONIC) >= when);
}

struct TimerFd(i32);

impl Drop for TimerFd {
    fn drop(&mut self) {
        posix_fs::sys_close(self.0).unwrap();
    }
}

#[def_test(user, serial)]
fn timerfd_past_namespace_deadline_expires_and_zero_disarms() {
    for clock in [CLOCK_MONOTONIC, CLOCK_BOOTTIME] {
        // Create before setns: interpretation belongs to the task arming the fd.
        let fd = TimerFd(sys_timerfd_create(clock as i32, TFD_NONBLOCK).unwrap() as i32);
        let _ns = shift(
            TimeSpec::from_parts(100, 0).unwrap(),
            TimeSpec::from_parts(200, 0).unwrap(),
        );
        let count = TestUserValue::<u64>::from_value(0).unwrap();
        for deadline in [clock_now(clock), TimeSpan::from_nanos(1), TimeSpan::ZERO] {
            let spec = TestUserValue::from_value(itimerspec {
                it_interval: timespec::from_time_span(TimeSpan::ZERO),
                it_value: timespec::from_time_span(deadline),
            })
            .unwrap();
            sys_timerfd_settime(
                fd.0,
                TFD_TIMER_ABSTIME,
                UserConstPtr::from(spec.as_user_ptr().cast_const()),
                UserPtr::default(),
            )
            .unwrap();
            let result = posix_fs::sys_read(fd.0, UserPtr::from(count.as_user_ptr() as usize), 8);
            if deadline.is_zero() {
                assert_eq!(LinuxError::from(result.unwrap_err()), LinuxError::EAGAIN);
            } else {
                assert_eq!(result, Ok(8));
                assert_eq!(count.read(), 1);
            }
        }
    }
}

#[def_test]
fn deadline_conversion_preserves_fraction_floor_and_upper_bound() {

    let offsets = TimeNamespaceOffsets {
        monotonic: TimeSpec::from_parts(2, 250_000_000).unwrap(),
        boottime: TimeSpec::from_parts(-3, 750_000_000).unwrap(),
    };
    assert_eq!(
        offsets.to_host(ClockId::Monotonic, TimeSpan::from_millis(1)),
        TimeSpan::ZERO
    );
    assert_eq!(
        offsets.to_host(ClockId::Monotonic, TimeSpan::from_millis(3250)),
        TimeSpan::from_secs(1)
    );
    assert_eq!(
        offsets.to_host(ClockId::Boottime, TimeSpan::from_secs(1)),
        TimeSpan::from_millis(3250)
    );
    assert_eq!(offsets.to_host(ClockId::Boottime, TimeSpan::MAX), TimeSpan::MAX);
    let distant = TimeSpan::new(i64::MAX as u64, 999_999_999);
    assert_eq!(offsets.to_host(ClockId::Realtime, distant), distant);
}

fn check_posix_absolute_timer(clock: u32) -> TestResult {
    let mut event = TestUserValue::<k_sigevent>::new().unwrap();
    let mut notify = event.read();
    notify.sigev_notify = SIGEV_NONE as _;
    event.write(notify);
    let id = TestUserValue::from_value(-1i32).unwrap();
    sys_timer_create(
        clock as _,
        UserPtr::from(event.as_user_ptr()).as_const(),
        UserPtr::from(id.as_user_ptr()),
    )
    .unwrap();
    let timer = id.read();
    // Keep the input positive even if the test runs just after boot.
    let deadline = clock_now(clock).saturating_add(TimeSpan::from_secs(600));
    let monotonic = TimeSpec::from_parts(-120, 0).unwrap();
    let boottime = TimeSpec::from_parts(360, 0).unwrap();
    let offset = if clock == CLOCK_MONOTONIC {
        monotonic
    } else {
        boottime
    };
    let setting = TestUserValue::from_value(itimerspec {
        it_interval: timespec::from_time_span(TimeSpan::ZERO),
        it_value: timespec::from_system_time(offset.adjust_span(deadline).unwrap()),
    })
    .unwrap();
    // Only the task arming the timer sees the shifted clocks.
    {
        let _ns = shift(monotonic, boottime);
        sys_timer_settime(
            timer,
            TIMER_ABSTIME as _,
            UserPtr::from(setting.as_user_ptr()).as_const(),
            UserPtr::default(),
        )
        .unwrap();
    }
    let before = clock_now(clock);
    sys_timer_gettime(timer, UserPtr::from(setting.as_user_ptr())).unwrap();
    let after = clock_now(clock);
    let remaining = setting.read().it_value.try_into_time_span().unwrap();
    sys_timer_delete(timer).unwrap();
    assert!(remaining >= deadline.saturating_sub(after));
    assert!(remaining <= deadline.saturating_sub(before));
    TestResult::Ok
}

#[def_test(user, serial)]
fn posix_timer_monotonic_absolute_uses_arming_namespace() -> TestResult {
    check_posix_absolute_timer(CLOCK_MONOTONIC)
}

#[def_test(user, serial)]
fn posix_timer_boottime_absolute_uses_arming_namespace() -> TestResult {
    check_posix_absolute_timer(CLOCK_BOOTTIME)
}
