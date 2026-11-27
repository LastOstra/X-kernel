// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Signed clock-ID parsing at the syscall boundary.

use kfd_objects::timerfd::TimerFdClock;
use ktime_types::{ClockId, CpuClockKind};
use linux_raw_sys::general::{
    __kernel_clockid_t, CLOCK_BOOTTIME, CLOCK_MONOTONIC, CLOCK_MONOTONIC_COARSE,
    CLOCK_MONOTONIC_RAW, CLOCK_PROCESS_CPUTIME_ID, CLOCK_REALTIME, CLOCK_REALTIME_COARSE,
    CLOCK_THREAD_CPUTIME_ID,
};

/// Parse supported clock IDs without unsigned wrapping.
/// Negative FD-encoded clocks are decoded by [`cpu_clock_target`]; unknown
/// positive IDs remain unsupported.
pub(super) fn parse_clock_id(raw: __kernel_clockid_t) -> Option<ClockId> {
    match raw {
        value if value == CLOCK_REALTIME as __kernel_clockid_t => Some(ClockId::Realtime),
        value if value == CLOCK_MONOTONIC as __kernel_clockid_t => Some(ClockId::Monotonic),
        value if value == CLOCK_PROCESS_CPUTIME_ID as __kernel_clockid_t => {
            Some(ClockId::ProcessCpu(CpuClockKind::Sched))
        }
        value if value == CLOCK_THREAD_CPUTIME_ID as __kernel_clockid_t => {
            Some(ClockId::ThreadCpu(CpuClockKind::Sched))
        }
        value if value == CLOCK_MONOTONIC_RAW as __kernel_clockid_t => Some(ClockId::MonotonicRaw),
        value if value == CLOCK_REALTIME_COARSE as __kernel_clockid_t => {
            Some(ClockId::RealtimeCoarse)
        }
        value if value == CLOCK_MONOTONIC_COARSE as __kernel_clockid_t => {
            Some(ClockId::MonotonicCoarse)
        }
        value if value == CLOCK_BOOTTIME as __kernel_clockid_t => Some(ClockId::Boottime),
        _ => None,
    }
}

bitflags::bitflags! {
    /// The flag field of an FD-encoded CPU clock id: the clock kind in the low
    /// two bits and the scope bit above them. PROF is the absence of both kind
    /// bits; the remaining high bits of the id carry the inverted target pid.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct CpuClockFlags: u32 {
        /// User-mode CPU time kind.
        const VIRT = 1 << 0;
        /// Scheduler execution-runtime kind.
        const SCHED = 1 << 1;
        /// Thread scope rather than process scope.
        const PERTHREAD = 1 << 2;
    }
}

impl CpuClockFlags {
    /// The two kind bits; PROF is their absence.
    const KIND: Self = Self::VIRT.union(Self::SCHED);
    /// Width of the flag field, where the pid field begins.
    const PID_SHIFT: u32 = Self::all().bits().trailing_ones();

    /// The clock kind, or `None` for the reserved both-kind-bits encoding.
    fn kind(self) -> Option<CpuClockKind> {
        CpuClockKind::from_cpuclock_which((self & Self::KIND).bits())
    }

    /// Whether the clock names a thread rather than a process.
    fn per_thread(self) -> bool {
        self.contains(Self::PERTHREAD)
    }
}

/// Decodes an FD-encoded CPU clock into its kind, scope and caller-namespace
/// target PID. The pid is stored inverted in the bits above the flag field; the
/// arithmetic shift of a negative value sign-extends, so the inverse recovers
/// the encoded PID.
fn cpu_clock_target(raw: i32) -> Option<(CpuClockKind, bool, u32)> {
    if raw >= 0 {
        return None;
    }
    let flags = CpuClockFlags::from_bits_truncate(raw as u32);
    let kind = flags.kind()?;
    let target = u32::try_from(!(raw >> CpuClockFlags::PID_SHIFT)).ok()?;
    Some((kind, flags.per_thread(), target))
}

/// Resolves a supported process CPU clock (any kind, never a thread
/// target) only when it names this process: zero means current, while a
/// nonzero PID is namespace-relative. Other-process targets need a permission
/// model this kernel does not have yet and stay unsupported. Kept pure (the PID
/// is passed in, not read from `current`) so the routing predicate is testable
/// without a live task context; `timer_create_clock` is its sole production
/// caller.
pub(super) fn current_process_cpu_clock(raw: i32, process_pid: u32) -> Option<CpuClockKind> {
    let (kind, per_thread, target) = cpu_clock_target(raw)?;
    (!per_thread && (target == 0 || target == process_pid)).then_some(kind)
}

/// Decodes the clock a `timer_create` may bind to, once, at the boundary:
/// the static wall clocks plus an FD-encoded CPU clock naming the caller. A
/// process clock must name this process (zero or its visible PID); a
/// per-thread clock must name the calling thread (zero or its namespace TID)
/// and resolves to `ThreadCpu`, so the scope rides in the discriminated
/// [`ClockId`] itself. Sibling-thread and other-process targets need remote
/// sampling this kernel does not wire yet and resolve to `None`. `ktimer`
/// receives the already-discriminated clock and never re-parses the ABI; the
/// supported subset is then selected by `PosixTimerClock::from_clock_id`,
/// exactly as `timerfd_clock` restricts a decoded clock for timerfd.
pub(super) fn timer_create_clock(raw: i32, process_pid: u32) -> Option<ClockId> {
    if raw < 0 {
        let (kind, per_thread, target) = cpu_clock_target(raw)?;
        if !per_thread {
            return current_process_cpu_clock(raw, process_pid).map(ClockId::ProcessCpu);
        }
        // A per-thread clock names the caller by zero or its own
        // namespace-relative TID; a sibling TID needs remote sampling.
        if target == 0 {
            return Some(ClockId::ThreadCpu(kind));
        }
        let thread = kprocess::current_user_thread();
        let process = thread.process();
        return (thread.task_number().nr_in(&process.active_pid_namespace()) == Some(target))
            .then_some(ClockId::ThreadCpu(kind));
    }
    parse_clock_id(raw)
}

/// Resolves the clocks supported by clock_gettime/getres for the caller.
pub(super) fn parse_query_clock_id(raw: __kernel_clockid_t, is_gettime: bool) -> Option<ClockId> {
    if let Some(clock) = parse_clock_id(raw) {
        return Some(clock);
    }
    let (kind, per_thread, target) = cpu_clock_target(raw)?;
    if target == 0 {
        // Zero names the current thread or process according to the
        // per-thread bit.
        return Some(if per_thread {
            ClockId::ThreadCpu(kind)
        } else {
            ClockId::ProcessCpu(kind)
        });
    }
    let thread = kprocess::current_user_thread();
    let process = thread.process();
    let tid_matches_current =
        thread.task_number().nr_in(&process.active_pid_namespace()) == Some(target);
    if per_thread {
        // A thread clock resolves to the calling thread for gettime and getres
        // alike: the thread path does not branch on the call kind.
        // The query sampler reads only the current task's counters and is not
        // routed to a target, so a sibling needs target-routed sampling (the
        // lock-free per-thread counters and cross-task SCHED read already
        // exist) — not timer delivery, which queries never perform.
        tid_matches_current.then_some(ClockId::ThreadCpu(kind))
    } else {
        // A process clock names the process by PID for both calls. Naming it by
        // the current thread's TID is a `clock_gettime`-only shortcut, because
        // getres requires the PID to identify the thread-group leader.
        (target == process.visible_pid() || (is_gettime && tid_matches_current))
            .then_some(ClockId::ProcessCpu(kind))
    }
}

/// Restrict a semantic clock to the set supported by timerfd.
pub(super) fn timerfd_clock(clock: ClockId) -> Option<TimerFdClock> {
    match clock {
        ClockId::Realtime => Some(TimerFdClock::Realtime),
        ClockId::Monotonic => Some(TimerFdClock::Monotonic),
        ClockId::Boottime => Some(TimerFdClock::Boottime),
        ClockId::ProcessCpu(_)
        | ClockId::ThreadCpu(_)
        | ClockId::MonotonicRaw
        | ClockId::RealtimeCoarse
        | ClockId::MonotonicCoarse => None,
    }
}

unittest::path_mod_test!(tests, "../../ut-tests/time_clock_id.rs");
