// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! System-wide busy CPU time, charged by the periodic tick.

use core::sync::atomic::{AtomicU64, Ordering};

/// Cumulative busy CPU time for the whole system, split by the context the
/// tick interrupted.
///
/// A task's own CPU-time counters die with it: a thread group releases its
/// ledger on exit, and nothing keeps that ledger once its identity is retired.
/// A system total therefore cannot be reconstructed by summing those ledgers,
/// so it is charged here — at the tick that spends the time, the one place that
/// sees busy time going by whichever task happens to be running.
///
/// One writer per CPU (its own periodic tick, IRQs masked) and readers in any
/// context, so the two columns are atomics advanced with relaxed adds; they
/// only ever grow.
struct BusyCpuTime {
    user_ns: AtomicU64,
    system_ns: AtomicU64,
}

impl BusyCpuTime {
    const fn new() -> Self {
        Self {
            user_ns: AtomicU64::new(0),
            system_ns: AtomicU64::new(0),
        }
    }

    fn charge(&self, user_tick: bool, tick_ns: u64) {
        let counter = if user_tick {
            &self.user_ns
        } else {
            &self.system_ns
        };
        counter.fetch_add(tick_ns, Ordering::Relaxed);
    }

    fn split(&self) -> (u64, u64) {
        (
            self.user_ns.load(Ordering::Relaxed),
            self.system_ns.load(Ordering::Relaxed),
        )
    }
}

static BUSY_CPU_TIME: BusyCpuTime = BusyCpuTime::new();

/// Charges one tick of a working CPU to the busy column `user_tick` selects.
///
/// `tick_ns` is the tick's duration; the caller has already established that
/// this CPU was running something, so a tick on the idle task is not charged
/// here.
pub fn charge(user_tick: bool, tick_ns: u64) {
    BUSY_CPU_TIME.charge(user_tick, tick_ns);
}

/// Cumulative user/system nanoseconds charged since boot.
pub fn cpu_time_ns() -> (u64, u64) {
    BUSY_CPU_TIME.split()
}
