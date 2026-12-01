// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Restart contract of the sleep syscall adapters.

use kerrno::LinuxError;
use kprocess::current_user_thread;
use ktime_types::{ClockId, TimeSpan};
use linux_raw_sys::general::{CLOCK_BOOTTIME, CLOCK_MONOTONIC, TIMER_ABSTIME, timespec};
use posix_types::{TimeSpanLike, UserConstPtr, UserPtr};
use unittest::{assert_eq, def_test};
use unittest_support::TestUserValue;

use super::{NanosleepRestartBlock, sys_clock_nanosleep, sys_nanosleep};
use crate::task::sys_restart_syscall;

/// A relative interval far enough in the future that a test never waits it
/// out; any completion is the interrupt path or a deliberately stale deadline.
const LONG: timespec = timespec {
    tv_sec: 3600,
    tv_nsec: 0,
};

/// A value no sleep path writes: remaining-time output must overwrite it for
/// the assertion on the copyout to mean anything.
const SENTINEL: timespec = timespec {
    tv_sec: -1,
    tv_nsec: -1,
};

fn reset_state() {
    ktask::current().clear_interrupt();
    current_user_thread().clear_restart_block();
}

fn take_nanosleep_restart() -> Option<NanosleepRestartBlock> {
    current_user_thread().take_restart_block::<NanosleepRestartBlock>()
}

fn const_timespec(value: &TestUserValue<timespec>) -> UserConstPtr<timespec> {
    UserConstPtr::from(UserPtr::from(value.as_user_ptr()))
}

fn monotonic_now() -> TimeSpan {
    khal::time::monotonic_time().span_since_origin()
}

/// The same interval as [`LONG`], for deadlines expressed as [`TimeSpan`].
fn long_span() -> TimeSpan {
    TimeSpan::from_secs(3600)
}

#[def_test(user, serial)]
fn test_nanosleep_interrupt_arms_restartblock_and_reports_remaining() {
    reset_state();
    let req = TestUserValue::<timespec>::from_value(LONG).unwrap();
    let rem = TestUserValue::<timespec>::from_value(SENTINEL).unwrap();

    ktask::current().interrupt();
    let err = sys_nanosleep(const_timespec(&req), UserPtr::from(rem.as_user_ptr()))
        .expect_err("an interrupted relative sleep must not report success");
    assert_eq!(LinuxError::from(err), LinuxError::ERESTART_RESTARTBLOCK);

    let block =
        take_nanosleep_restart().expect("interrupted relative sleep must arm a restart-block");
    assert_eq!(block.clock, ClockId::Monotonic);

    // The deadline was captured at entry, so the reported remainder is the
    // requested interval minus the (negligible) test execution time.
    let reported = rem.read();
    assert!(reported.tv_sec == 3599 || reported.tv_sec == 3600);
}

#[def_test(user, serial)]
fn test_nanosleep_elapsed_deadline_completes_before_interrupt() {
    reset_state();
    let req = TestUserValue::<timespec>::from_value(timespec {
        tv_sec: 0,
        tv_nsec: 0,
    })
    .unwrap();
    let rem = TestUserValue::<timespec>::from_value(SENTINEL).unwrap();

    // Expiry progress wins over a pending interrupt: the completed sleep
    // reports neither an interruption nor remaining time.
    ktask::current().interrupt();
    let value = sys_nanosleep(const_timespec(&req), UserPtr::from(rem.as_user_ptr())).unwrap();
    assert_eq!(value, 0);
    assert!(take_nanosleep_restart().is_none());
    assert_eq!(rem.read().tv_sec, -1);

    // The interrupt was not consumed by the completed sleep.
    ktask::current().clear_interrupt();
}

#[def_test(user, serial)]
fn test_clock_nanosleep_boottime_relative_interrupt_arms_boottime_domain() {
    reset_state();
    let req = TestUserValue::<timespec>::from_value(LONG).unwrap();

    ktask::current().interrupt();
    let err = sys_clock_nanosleep(
        CLOCK_BOOTTIME as _,
        0,
        const_timespec(&req),
        UserPtr::from(0usize),
    )
    .expect_err("an interrupted relative sleep must not report success");
    assert_eq!(LinuxError::from(err), LinuxError::ERESTART_RESTARTBLOCK);

    let block =
        take_nanosleep_restart().expect("interrupted relative sleep must arm a restart-block");
    assert_eq!(block.clock, ClockId::Boottime);
}

#[def_test(user, serial)]
fn test_clock_nanosleep_absolute_interrupt_returns_restarts_without_block() {
    reset_state();
    let deadline = monotonic_now().saturating_add(long_span());
    let req = TestUserValue::<timespec>::from_value(timespec::from_time_span(deadline)).unwrap();
    let rem = TestUserValue::<timespec>::from_value(SENTINEL).unwrap();

    // An absolute deadline is re-runnable as the original syscall: interrupted
    // sleeps report no remaining time and arm no restart-block.
    ktask::current().interrupt();
    let err = sys_clock_nanosleep(
        CLOCK_MONOTONIC as _,
        TIMER_ABSTIME,
        const_timespec(&req),
        UserPtr::from(rem.as_user_ptr()),
    )
    .expect_err("an interrupted absolute sleep must not report success");
    assert_eq!(LinuxError::from(err), LinuxError::ERESTARTNOHAND);
    assert!(take_nanosleep_restart().is_none());
    assert_eq!(rem.read().tv_sec, -1);
}

#[def_test(user, serial)]
fn test_restart_syscall_resumes_nanosleep_with_same_deadline_then_completes() {
    reset_state();

    // A resumed sleep that is interrupted again re-arms the deadline captured
    // when the sleep first started, so restarts cannot extend the interval.
    let original = monotonic_now().saturating_add(long_span());
    current_user_thread().arm_restart_block(NanosleepRestartBlock {
        clock: ClockId::Monotonic,
        expires: original,
        rem: 0,
    });
    ktask::current().interrupt();
    let err =
        sys_restart_syscall().expect_err("an interrupted resume must return a restart code");
    assert_eq!(LinuxError::from(err), LinuxError::ERESTART_RESTARTBLOCK);
    let resumed =
        take_nanosleep_restart().expect("interrupted resume must re-arm the same deadline");
    assert_eq!(resumed.expires, original);

    // A deadline already in the past completes the sleep instead of arming again.
    current_user_thread().arm_restart_block(NanosleepRestartBlock {
        clock: ClockId::Monotonic,
        expires: TimeSpan::ZERO,
        rem: 0,
    });
    let value = sys_restart_syscall().expect("an expired restart completes the sleep");
    assert_eq!(value, 0);
    assert!(take_nanosleep_restart().is_none());
}
