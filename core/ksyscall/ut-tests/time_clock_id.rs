// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use kerrno::KError;
use posix_types::{UserConstPtr, UserPtr};
use unittest::{assert_eq, def_test};

use super::*;

#[def_test]
fn supported_clock_ids_keep_their_signed_abi_identity() {
    for (raw, expected) in [
        (CLOCK_REALTIME as i32, ClockId::Realtime),
        (CLOCK_MONOTONIC as i32, ClockId::Monotonic),
        (
            CLOCK_PROCESS_CPUTIME_ID as i32,
            ClockId::ProcessCpu(CpuClockKind::Sched),
        ),
        (
            CLOCK_THREAD_CPUTIME_ID as i32,
            ClockId::ThreadCpu(CpuClockKind::Sched),
        ),
        (CLOCK_MONOTONIC_RAW as i32, ClockId::MonotonicRaw),
        (CLOCK_REALTIME_COARSE as i32, ClockId::RealtimeCoarse),
        (CLOCK_MONOTONIC_COARSE as i32, ClockId::MonotonicCoarse),
        (CLOCK_BOOTTIME as i32, ClockId::Boottime),
    ] {
        assert_eq!(parse_clock_id(raw), Some(expected));
        assert_eq!(super::super::sys_clock_getres(raw, UserPtr::default()), Ok(0));
    }
}

/// An FD-encoded CPU clock carries the kind in the low bits and the
/// caller-namespace PID (or zero for "current") inverted above them; the
/// per-thread bit picks a thread clock.
#[def_test]
fn fd_encoded_cpu_clocks_decode_kind_scope_and_target() {
    // Each kind at zero target, once per scope.
    assert_eq!(cpu_clock_target(-8), Some((CpuClockKind::Prof, false, 0)));
    assert_eq!(cpu_clock_target(-7), Some((CpuClockKind::Virt, false, 0)));
    assert_eq!(cpu_clock_target(-6), Some((CpuClockKind::Sched, false, 0)));
    assert_eq!(cpu_clock_target(-4), Some((CpuClockKind::Prof, true, 0)));
    assert_eq!(cpu_clock_target(-3), Some((CpuClockKind::Virt, true, 0)));
    assert_eq!(cpu_clock_target(-2), Some((CpuClockKind::Sched, true, 0)));
    // A nonzero target inverts into the bits above the flags: -48 names PID 5.
    assert_eq!(cpu_clock_target(-48), Some((CpuClockKind::Prof, false, 5)));
    // The kind field is masked to two bits: which == 3 is reserved for the
    // file-descriptor-encoded dynamic clocks, and non-negative IDs never use
    // this encoding.
    assert_eq!(cpu_clock_target(-1), None);
    assert_eq!(cpu_clock_target(-29), None);
    assert_eq!(cpu_clock_target(2), None);
}

/// A validating call decodes the clock once at the boundary: the static wall
/// clocks pass through, an FD-encoded CPU clock naming the caller becomes a
/// typed `ProcessCpu` or `ThreadCpu`, and a target this process cannot name
/// resolves to `None` so `ktimer` receives a discriminated `ClockId` and never
/// re-parses the ABI. Whether a decoded clock can be armed at all is
/// `ktimer`'s decision, so a thread clock resolves here.
///
/// Runs in a user context: decoding a nonzero target resolves the caller's own
/// thread and group numbers.
#[def_test(user, serial)]
fn validated_clock_decodes_once_at_the_boundary() {
    assert_eq!(
        validated_clock_id(CLOCK_MONOTONIC as i32),
        Some(ClockId::Monotonic)
    );
    assert_eq!(
        validated_clock_id(-8),
        Some(ClockId::ProcessCpu(CpuClockKind::Prof))
    );
    assert_eq!(
        validated_clock_id(-7),
        Some(ClockId::ProcessCpu(CpuClockKind::Virt))
    );
    assert_eq!(
        validated_clock_id(-6),
        Some(ClockId::ProcessCpu(CpuClockKind::Sched))
    );
    assert_eq!(
        validated_clock_id(-4),
        Some(ClockId::ThreadCpu(CpuClockKind::Prof))
    );
    assert_eq!(
        validated_clock_id(-2),
        Some(ClockId::ThreadCpu(CpuClockKind::Sched))
    );
    // PID 5 is not this process, and the reserved kind field names no clock.
    assert_eq!(validated_clock_id(-48), None);
    assert_eq!(validated_clock_id(-1), None);
}

/// A zero-target FD-encoded clock resolves for queries exactly like the named
/// clocks, selecting the caller's process or thread by the per-thread bit.
#[def_test(user, serial)]
fn zero_target_fd_clocks_resolve_for_the_caller() {
    assert_eq!(
        sampled_clock_id(-8),
        Some(ClockId::ProcessCpu(CpuClockKind::Prof))
    );
    assert_eq!(
        sampled_clock_id(-7),
        Some(ClockId::ProcessCpu(CpuClockKind::Virt))
    );
    assert_eq!(
        sampled_clock_id(-6),
        Some(ClockId::ProcessCpu(CpuClockKind::Sched))
    );
    assert_eq!(
        sampled_clock_id(-4),
        Some(ClockId::ThreadCpu(CpuClockKind::Prof))
    );
    assert_eq!(
        sampled_clock_id(-3),
        Some(ClockId::ThreadCpu(CpuClockKind::Virt))
    );
    assert_eq!(
        sampled_clock_id(-2),
        Some(ClockId::ThreadCpu(CpuClockKind::Sched))
    );
    // The named process clock equals its FD encoding at zero resolution cost.
    assert_eq!(
        super::super::sys_clock_getres(-8, UserPtr::default()),
        Ok(0)
    );
    assert_eq!(
        super::super::sys_clock_getres(-4, UserPtr::default()),
        Ok(0)
    );
}

/// A thread clock encoded with the calling thread's own TID resolves for
/// `clock_gettime` and `clock_getres` alike, because the caller is always a
/// member of its own group. The gettime exception (naming a process by the
/// current task's TID) belongs only to the process branch, so it must not gate
/// the shared thread-target match.
#[def_test(user, serial)]
fn own_tid_thread_clock_resolves_for_gettime_and_getres() {
    let tid = kprocess::current_user_tid();
    // make_thread_cpuclock(tid, CPUCLOCK_PROF) = ((~tid) << 3) | PERTHREAD | PROF.
    let thread_clock = ((!(tid as i32)) << 3) | 4;
    assert_eq!(
        sampled_clock_id(thread_clock),
        Some(ClockId::ThreadCpu(CpuClockKind::Prof))
    );
    assert_eq!(
        validated_clock_id(thread_clock),
        Some(ClockId::ThreadCpu(CpuClockKind::Prof))
    );
    assert_eq!(
        super::super::sys_clock_getres(thread_clock, UserPtr::default()),
        Ok(0)
    );
}

/// Unknown, CLOCKFD-shaped, and other-process FD-encoded clock IDs stay
/// rejected at every entry point. Runs in a user context: decoding an encoded
/// target resolves the caller's thread identity before rejecting it.
#[def_test(user, serial)]
fn negative_fd_and_unknown_clock_ids_fail_before_user_memory_access() {
    // CLOCKFD uses low bits 3; -29 encodes fd 3. Dynamic clocks are not
    // implemented, and must remain rejected instead of wrapping to unsigned
    // IDs. i32::MIN encodes a huge PID that names no live task of this
    // process, so it is rejected too; the same number with the per-thread bit
    // names no thread of this process and stays rejected for `clock_getres`,
    // which accepts a thread clock only for a group member.
    for raw in [i32::MIN, i32::MIN | 4, -29, -1, 8, 9, 11, i32::MAX] {
        assert_eq!(parse_clock_id(raw), None);
        assert_eq!(
            super::super::sys_clock_gettime(raw, UserPtr::default()),
            Err(KError::InvalidInput)
        );
        assert_eq!(
            super::super::sys_clock_getres(raw, UserPtr::default()),
            Err(KError::InvalidInput)
        );
        assert_eq!(
            super::super::sys_clock_settime(raw, UserConstPtr::default()),
            Err(KError::InvalidInput)
        );
        assert_eq!(
            super::super::sys_clock_nanosleep(raw, 0, UserConstPtr::default(), UserPtr::default()),
            Err(KError::InvalidInput)
        );
        assert_eq!(
            super::super::sys_timerfd_create(raw, 0),
            Err(KError::InvalidInput)
        );
    }
}

#[def_test]
fn operation_specific_clock_restrictions_keep_existing_errors() {
    for (raw, clock) in [
        (
            CLOCK_PROCESS_CPUTIME_ID as i32,
            ClockId::ProcessCpu(CpuClockKind::Sched),
        ),
        (
            CLOCK_THREAD_CPUTIME_ID as i32,
            ClockId::ThreadCpu(CpuClockKind::Sched),
        ),
        (CLOCK_MONOTONIC_RAW as i32, ClockId::MonotonicRaw),
        (CLOCK_REALTIME_COARSE as i32, ClockId::RealtimeCoarse),
        (CLOCK_MONOTONIC_COARSE as i32, ClockId::MonotonicCoarse),
    ] {
        let sleep_error = if clock == ClockId::MonotonicRaw {
            KError::OperationNotSupported
        } else {
            KError::InvalidInput
        };
        assert_eq!(timerfd_clock(clock), None);
        assert_eq!(
            super::super::sys_clock_nanosleep(raw, 0, UserConstPtr::default(), UserPtr::default()),
            Err(sleep_error)
        );
        assert_eq!(
            super::super::sys_timerfd_create(raw, 0),
            Err(KError::InvalidInput)
        );
        assert_eq!(
            super::super::sys_clock_settime(raw, UserConstPtr::default()),
            Err(KError::InvalidInput)
        );
    }
    for (clock, expected) in [
        (ClockId::Realtime, TimerFdClock::Realtime),
        (ClockId::Monotonic, TimerFdClock::Monotonic),
        (ClockId::Boottime, TimerFdClock::Boottime),
    ] {
        assert_eq!(timerfd_clock(clock), Some(expected));
    }
}
