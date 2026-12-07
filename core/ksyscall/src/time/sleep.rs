// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Sleep-related time syscall adapters.

use kerrno::{KError, KResult, LinuxError};
use kprocess::current_user_thread;
use ktask::future::{
    block_on_interruptible, sleep_until, sleep_until_boottime, sleep_until_realtime,
};
use ktime_types::{BoottimeInstant, ClockId, MonotonicInstant, TimeSpan};
use linux_raw_sys::general::{__kernel_clockid_t, TIMER_ABSTIME, timespec};
use osvm::VirtPtr;
use posix_types::{TimeSpanLike, UserConstPtr, UserPtr};

use super::clock_id::parse_clock_id;

/// Kernel-owned arguments needed to resume a relative sleep.
///
/// `clock` is the sleep's base domain (`Monotonic` or `Boottime`), `expires` the
/// absolute deadline captured against that clock when the wait was first armed,
/// and `rem` the user remaining-time pointer (zero when absent). The value lives
/// only in this crate; `kprocess` stores it in an opaque per-thread slot.
#[derive(Clone, Copy)]
pub(crate) struct NanosleepRestartBlock {
    clock: ClockId,
    expires: TimeSpan,
    rem: usize,
}

impl NanosleepRestartBlock {
    /// Remaining sleep at the current clock reading.
    ///
    /// A deadline already in the past yields [`TimeSpan::ZERO`], so an interrupt
    /// that races expiry completes the sleep instead of restarting it.
    fn remaining(self) -> TimeSpan {
        match self.clock {
            ClockId::Boottime => BoottimeInstant::from_span_since_origin(self.expires)
                .saturating_duration_since(ktime::boottime()),
            _ => MonotonicInstant::from_span_since_origin(self.expires)
                .saturating_duration_since(khal::time::monotonic_time()),
        }
    }

    /// Sleeps to the stored deadline, arming a restart on signal interrupt.
    ///
    /// Shared by the first syscall entry and the `restart_syscall(2)` resume. A
    /// later interrupt re-arms the same absolute deadline, so the original
    /// interval is not extended. Expiry wins over a pending interrupt. With a
    /// remaining-time pointer, a deadline that races expiry completes the sleep
    /// and a copyout fault propagates without arming; without one, an interrupt
    /// always arms the restart.
    pub(crate) fn sleep(self) -> KResult<isize> {
        match sleep_domain(self.clock, self.expires) {
            Ok(()) => Ok(0),
            Err(err) if LinuxError::from(err) == LinuxError::EINTR => {
                if let Some(rem) = UserPtr::<timespec>::from(self.rem).check_non_null() {
                    let remaining = self.remaining();
                    if remaining.is_zero() {
                        return Ok(0);
                    }
                    rem.write_vm(timespec::from_time_span(remaining))?;
                }
                current_user_thread().arm_restart_block(self);
                Err(KError::from(LinuxError::ERESTART_RESTARTBLOCK))
            }
            Err(err) => Err(err),
        }
    }
}

/// Blocks on an absolute monotonic- or boottime-domain deadline.
///
/// Operation progress wins over a pending interrupt; a signal interrupt surfaces
/// as [`KError::Interrupted`], while clock registration errors propagate unchanged.
fn sleep_domain(clock: ClockId, expires: TimeSpan) -> KResult<()> {
    match clock {
        ClockId::Boottime => {
            let deadline = BoottimeInstant::from_span_since_origin(expires);
            block_on_interruptible(sleep_until_boottime(deadline))
                .map_err(KError::from)
                .and_then(|inner| inner)
        }
        _ => {
            let deadline = MonotonicInstant::from_span_since_origin(expires);
            block_on_interruptible(sleep_until(deadline)).map_err(KError::from)
        }
    }
}

/// Sleeps for the requested relative duration.
///
/// A signal interrupt returns [`LinuxError::ERESTART_RESTARTBLOCK`] with the
/// absolute monotonic deadline stored on the current thread, not a userspace
/// `EINTR`. When a handler runs the code becomes `EINTR` and the block is dropped
/// (`SA_RESTART` does not restart a timed sleep); with no handler delivered the
/// user-return path rewrites the syscall number to `restart_syscall`. Default
/// `SIGCONT` is dequeued as `Continue`, not as a handler, so it neither converts
/// the code to `EINTR` nor suppresses the rewrite.
pub(crate) fn sys_nanosleep(req: UserConstPtr<timespec>, rem: UserPtr<timespec>) -> KResult<isize> {
    let req = req.read_vm()?.try_into_time_span()?;
    debug!("sys_nanosleep <= req: {req:?}");
    let expires = khal::time::monotonic_time()
        .span_since_origin()
        .saturating_add(req);
    NanosleepRestartBlock {
        clock: ClockId::Monotonic,
        expires,
        rem: rem.as_ptr() as usize,
    }
    .sleep()
}

/// Sleeps against a specific clock, optionally using an absolute deadline.
///
/// Absolute deadlines at or before the current clock complete immediately and do
/// not report a remaining relative duration. A relative interrupt arms a
/// restart-block as in [`sys_nanosleep`]; an absolute interrupt returns
/// [`LinuxError::ERESTARTNOHAND`] so the original syscall replays with the same
/// absolute deadline, without a remaining-time report or a restart-block.
pub(crate) fn sys_clock_nanosleep(
    clock_id: __kernel_clockid_t,
    flags: u32,
    req: UserConstPtr<timespec>,
    rem: UserPtr<timespec>,
) -> KResult<isize> {
    let clock = parse_clock_id(clock_id).ok_or_else(|| {
        warn!("Unsupported clock_id: {clock_id}");
        KError::InvalidInput
    })?;
    match clock {
        ClockId::Realtime | ClockId::Monotonic | ClockId::Boottime => {}
        ClockId::MonotonicRaw => return Err(KError::OperationNotSupported),
        ClockId::ProcessCpu
        | ClockId::ThreadCpu
        | ClockId::RealtimeCoarse
        | ClockId::MonotonicCoarse => {
            warn!("Unsupported clock_id: {clock_id}");
            return Err(KError::InvalidInput);
        }
    }

    let absolute = flags & TIMER_ABSTIME != 0;
    let raw_req = req.read_vm()?;
    if absolute {
        return sleep_absolute(clock, raw_req);
    }

    let value = raw_req.try_into_time_span()?;
    let (clock, expires) = match clock {
        ClockId::Boottime => (
            ClockId::Boottime,
            ktime::boottime().span_since_origin().saturating_add(value),
        ),
        _ => (
            ClockId::Monotonic,
            khal::time::monotonic_time()
                .span_since_origin()
                .saturating_add(value),
        ),
    };
    debug!("sys_clock_nanosleep <= clock_id: {clock_id}, flags: {flags}, expires: {expires:?}");
    NanosleepRestartBlock {
        clock,
        expires,
        rem: rem.as_ptr() as usize,
    }
    .sleep()
}

/// Sleeps to an absolute deadline against `clock`.
///
/// A signal interrupt returns [`LinuxError::ERESTARTNOHAND`]: the original
/// syscall carries the same absolute deadline, so it replays directly without a
/// restart-block or a remaining-time report.
fn sleep_absolute(clock: ClockId, raw_req: timespec) -> KResult<isize> {
    let outcome = if clock == ClockId::Realtime {
        let deadline = posix_types::try_into_realtime_deadline(raw_req)?;
        block_on_interruptible(sleep_until_realtime(deadline))
            .map_err(KError::from)
            .and_then(|inner| inner)
    } else {
        let deadline = raw_req.try_into_time_span()?;
        let ns = kprocess::current_user_process().nsproxy()?;
        sleep_domain(clock, ns.time_ns().offsets().to_host(clock, deadline))
    };
    match outcome {
        Ok(()) => Ok(0),
        Err(err) if LinuxError::from(err) == LinuxError::EINTR => {
            Err(KError::from(LinuxError::ERESTARTNOHAND))
        }
        Err(err) => Err(err),
    }
}

unittest::path_mod_test!(tests, "../../ut-tests/time/sleep/tests.rs");
