// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Raw CPU-time sample shared by accounting and CPU-timer expiry.

use crate::TimeSpan;

/// Which CPU-time signal a CPU clock reports.
///
/// The three kinds are the only CPU clocks an encoded clock ID can name; every
/// consumer of a CPU clock — `clock_gettime`, POSIX timer expiry, interval
/// timers — selects one reading from the same raw sample through
/// [`CpuClockKind::span`].
///
/// The discriminants are the CPU-timer base indices every consumer caches
/// against, so a kind also names the slot holding its expiry times.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CpuClockKind {
    /// User plus system CPU time.
    Prof  = 0,
    /// User-mode CPU time only.
    Virt  = 1,
    /// Scheduler execution runtime.
    Sched = 2,
}

impl CpuClockKind {
    /// Names a kind from the kind field of an encoded CPU clock ID. The value
    /// above these three denotes a dynamic clock resolved through a file
    /// descriptor, which is not a CPU-time signal and stays unsupported.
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
    /// This is the single expression of the sample-to-clock mapping: PROF is
    /// the split sum, VIRT the user part, SCHED the scheduler runtime. Clocks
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
