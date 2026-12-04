// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Signed clock-ID parsing at the syscall boundary.

use alloc::sync::Arc;

use kfd_objects::timerfd::TimerFdClock;
use kprocess::{AsThread, PidNamespace, Process, procfs};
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

/// Resolves an FD-encoded CPU clock against the calling thread: the kind and
/// scope its bits name, with the target required to name the caller — the
/// caller's own process or one of its threads. A clock naming another task
/// stays unresolved, because reading a foreign process's CPU time needs a
/// permission model this kernel does not have yet.
///
/// `sampling` marks a call that reads the calling thread's own counters. Such
/// a call may name the process clock by the caller's TID, and reaches a thread
/// clock only when it names the caller, since it cannot route a sample to
/// another thread. A validating call performs no sample: it requires a
/// thread-scope target to name one of the caller's group threads and a
/// process-scope target to name the group by its PID, the number that
/// identifies the thread-group leader.
fn caller_cpu_clock(raw: i32, sampling: bool) -> Option<ClockId> {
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
    let namespace = process.active_pid_namespace();
    let names_caller = thread.task_number().nr_in(&namespace) == Some(target);
    if per_thread {
        let resolves = if sampling {
            names_caller
        } else {
            names_group_thread(process, &namespace, target)
        };
        resolves.then_some(ClockId::ThreadCpu(kind))
    } else {
        (target == process.visible_pid() || (sampling && names_caller))
            .then_some(ClockId::ProcessCpu(kind))
    }
}

/// Decodes the clock a validating call may name — `timer_create` and
/// `clock_getres` take no sample, so the target must name this process or one
/// of its group's threads. A thread clock is a clock this kernel can name but
/// cannot arm a timer on, so it resolves here and `ktimer` reports it as
/// unsupported — the same answer the named thread clock gets. Only a clock no
/// caller of this process can name resolves to `None`, which the syscall
/// rejects as an invalid clock ID.
pub(super) fn validated_clock_id(raw: __kernel_clockid_t) -> Option<ClockId> {
    parse_clock_id(raw).or_else(|| caller_cpu_clock(raw, false))
}

/// Decodes the clock `clock_gettime` samples. Sampling reads the calling
/// thread's own counters, so a thread clock resolves only when it names the
/// caller, which may also name its process by its own TID.
pub(super) fn sampled_clock_id(raw: __kernel_clockid_t) -> Option<ClockId> {
    parse_clock_id(raw).or_else(|| caller_cpu_clock(raw, true))
}

/// Whether `number` names one of `process`'s threads in `namespace`, the same
/// view `/proc/<pid>/task` directory entries present.
fn names_group_thread(process: &Arc<Process>, namespace: &Arc<PidNamespace>, number: u32) -> bool {
    procfs::thread_ids(process).into_iter().any(|tid| {
        procfs::thread_task(tid)
            .ok()
            .is_some_and(|task| task.as_thread().task_number().nr_in(namespace) == Some(number))
    })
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
