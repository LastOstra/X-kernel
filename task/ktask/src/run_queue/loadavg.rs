// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! System load averages, sampled independently of readers on the scheduler clock.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use kspin::{SpinNoIrq, static_lock};

use super::RUN_QUEUES;
use crate::TaskState;

const PERIOD_NS: u64 = 5_000_000_000;
// Linux's 11-bit fixed point approximations of exp(-5 s / window).
const ONE: u64 = 1 << 11;
const DECAY: [u64; 3] = [1884, 2014, 2037];
const SYSINFO_SHIFT: u32 = 16 - 11;

static BLOCKED: AtomicUsize = AtomicUsize::new(0);
static NEXT_SAMPLE: AtomicU64 = AtomicU64::new(PERIOD_NS);
static_lock! {
    static HISTORY: SpinNoIrq<History> = SpinNoIrq::new(History::new());
}

/// A charge belongs to the parked task even if its successful waker runs on another CPU.
pub(crate) struct BlockedLoad(AtomicBool);

impl BlockedLoad {
    pub(crate) const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    pub(crate) fn enter(&self, state: TaskState, idle_wait: bool) {
        if !idle_wait && matches!(state, TaskState::Blocked | TaskState::BlockedKillable) {
            // Only the running task can park. Arm before it publishes a wakeable state.
            sample(khal::time::monotonic_time_nanos());
            BLOCKED.fetch_add(1, Ordering::Relaxed);
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[cfg(unittest)]
    pub(crate) fn is_charged(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(crate) fn leave(&self) {
        if self.0.swap(false, Ordering::Relaxed) {
            sample(khal::time::monotonic_time_nanos());
            BLOCKED.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Number of queued or running non-idle tasks across the initialized run queues.
pub fn runnable_task_count() -> usize {
    (0..RUN_QUEUES.0.len())
        .filter_map(|cpu| RUN_QUEUES.try_get(cpu))
        .map(|rq| rq.nr_running.load(Ordering::Relaxed))
        .sum()
}

struct History {
    periods: u64,
    averages: [u64; 3],
}

impl History {
    const fn new() -> Self {
        Self {
            periods: 0,
            averages: [0; 3],
        }
    }

    fn update(&mut self, now_ns: u64, active: usize) {
        let period_index = now_ns / PERIOD_NS;
        let elapsed = period_index.saturating_sub(self.periods);
        if elapsed == 0 {
            return;
        }
        self.periods = period_index;
        // Leave headroom to convert to Linux's 16 fractional ABI bits.
        let active = (active as u64).min(u64::MAX >> 16) * ONE;
        for (old, decay) in self.averages.iter_mut().zip(DECAY) {
            let factor = fixed_power(decay, elapsed);
            let weighted = u128::from(*old) * u128::from(factor)
                + u128::from(active) * u128::from(ONE - factor);
            // Linux rounds a rising average up and a falling average down.
            let bias = if active >= *old { ONE - 1 } else { 0 };
            *old = ((weighted + u128::from(bias)) / u128::from(ONE)) as u64;
        }
    }
}

// Rounded fixed-point exponentiation, including long periods of tickless idle.
fn fixed_power(mut factor: u64, mut periods: u64) -> u64 {
    let mut product = ONE;
    while periods != 0 {
        if periods & 1 != 0 {
            product = (product * factor + ONE / 2) / ONE;
        }
        periods >>= 1;
        factor = (factor * factor + ONE / 2) / ONE;
    }
    product
}

pub(crate) fn sample(now_ns: u64) {
    sample_if_due(now_ns, &NEXT_SAMPLE, &HISTORY, || {
        runnable_task_count().saturating_add(BLOCKED.load(Ordering::Relaxed))
    });
}

fn sample_if_due(
    now_ns: u64,
    next: &AtomicU64,
    history: &SpinNoIrq<History>,
    active: impl FnOnce() -> usize,
) {
    if now_ns < next.load(Ordering::Relaxed) {
        return;
    }
    // Park and wake paths may hold a run-queue lock. Leave the deadline
    // pending on contention so the next sampling point can retry.
    let Some(mut history) = history.try_lock() else {
        return;
    };
    // Concurrent timer IRQs and remote wakeups can reach the same deadline.
    if now_ns / PERIOD_NS > history.periods {
        history.update(now_ns, active());
        next.store(
            history.periods.saturating_add(1).saturating_mul(PERIOD_NS),
            Ordering::Relaxed,
        );
    }
}

/// One-, five- and fifteen-minute system load in Linux SI_LOAD_SHIFT units.
pub fn load_averages() -> [u64; 3] {
    sample(khal::time::monotonic_time_nanos());
    HISTORY.lock().averages.map(|value| value << SYSINFO_SHIFT)
}

unittest::path_mod_test!(tests_loadavg, "../../ut-tests/run_queue/loadavg.rs");
