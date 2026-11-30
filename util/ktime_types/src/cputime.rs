// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Raw CPU-time sample shared by accounting and CPU-timer expiry.

use crate::TimeSpan;

/// Which CPU-time signal a CPU clock reports, mirroring Linux `CPUCLOCK_*`.
///
/// The three kinds are the only CPU clocks Linux encodes into a clock ID
/// (`CPUCLOCK_PROF`, `CPUCLOCK_VIRT`, `CPUCLOCK_SCHED`); every consumer of a
/// CPU clock — `clock_gettime`, POSIX timer expiry, interval timers — selects
/// one reading from the same raw sample through [`CpuClockKind::span`].
///
/// The discriminants mirror the Linux `CPUCLOCK_*` values, which double as the
/// `posix_cputimers` base indices every CPU-timer consumer caches against.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CpuClockKind {
    /// User plus system CPU time (`CPUCLOCK_PROF`).
    Prof  = 0,
    /// User-mode CPU time only (`CPUCLOCK_VIRT`).
    Virt  = 1,
    /// Scheduler execution runtime (`CPUCLOCK_SCHED`).
    Sched = 2,
}

impl CpuClockKind {
    /// Names a kind from the Linux `CPUCLOCK_WHICH` field of an encoded CPU
    /// clock. `CLOCKFD` (the next value) denotes a dynamic clock resolved
    /// through a file descriptor and stays unsupported.
    pub fn from_cpuclock_which(which: u32) -> Option<Self> {
        match which {
            0 => Some(Self::Prof),
            1 => Some(Self::Virt),
            2 => Some(Self::Sched),
            _ => None,
        }
    }

    /// Selects this clock's reading from one raw sample.
    ///
    /// This is the single expression of Linux `store_samples()`: PROF is the
    /// split sum, VIRT the user part, SCHED the scheduler runtime. CPU clocks
    /// and timers consume the raw sample; only stat-style views adjust it.
    pub fn span(self, sample: &TaskCputime) -> TimeSpan {
        match self {
            Self::Prof => TimeSpan::from_nanos(sample.utime.saturating_add(sample.stime)),
            Self::Virt => TimeSpan::from_nanos(sample.utime),
            Self::Sched => TimeSpan::from_nanos(sample.sum_exec_runtime),
        }
    }
}

/// One raw CPU-time sample of a thread or thread group: the tick-classified
/// user/system split plus the scheduler runtime it is accounted against.
///
/// CPU-timer expiry consumes this raw sample directly, so all timers polled
/// from one snapshot share a single time base. Only stat/getrusage/wait-style
/// views scale the split against the runtime through a monotonic adjustment
/// history; the adjusted values never drive timer deadlines.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TaskCputime {
    /// Raw user-mode CPU time in nanoseconds.
    pub utime: u64,
    /// Raw kernel-mode CPU time in nanoseconds.
    pub stime: u64,
    /// Scheduler execution runtime in nanoseconds.
    pub sum_exec_runtime: u64,
}

impl TaskCputime {
    /// Adds one member's raw split and scheduler runtime, saturating like the
    /// surrounding group ledger.
    pub fn add(&mut self, utime: u64, stime: u64, runtime: u64) {
        self.utime = self.utime.saturating_add(utime);
        self.stime = self.stime.saturating_add(stime);
        self.sum_exec_runtime = self.sum_exec_runtime.saturating_add(runtime);
    }
}
