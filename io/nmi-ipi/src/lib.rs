// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Periodic NMI sampling through an ordinary timer on a neighboring CPU.
//!
//! Each present CPU observes its successor in a frozen ring. Timer callbacks
//! send only KIRQ NMI IPI requests; receiving CPUs execute the consumer in NMI.
//! This source needs at least two CPUs and functioning timer IRQs on an observer.
//! It cannot detect loss of timer IRQs on every CPU. CPU hotplug is unsupported;
//! Stop every participant successfully before restarting any of them.

#![no_std]

use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use kcpu_id_map::{LogicalCpuId, for_each_present_logical_cpu};
use kiface_cpu_api::CurrentCpuIf;
use kplat::nm_irq::NmiCb;
use kspin::NoPreemptIrqSave;
use ktime_types::TimeSpan;
use lazyinit::LazyInit;

/// Observation granularity. Consumer periods must be at least this long.
/// Polling bounds startup/restart latency independently of the target's period.
pub const POLL_INTERVAL: TimeSpan = TimeSpan::from_millis(10);

struct Sample {
    period_ns: AtomicU64,
    next_due_ns: AtomicU64,
    callback: AtomicPtr<()>,
}

impl Sample {
    const fn new() -> Self {
        Self {
            period_ns: AtomicU64::new(0),
            next_due_ns: AtomicU64::new(0),
            callback: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    fn poll(&self, now_ns: u64, mut send: impl FnMut() -> bool) {
        // Release start publishes the initial deadline. Timers never inspect
        // callback storage; the target's NMI dispatcher owns callback execution.
        let period_ns = self.period_ns.load(Ordering::Acquire);
        let due_ns = self.next_due_ns.load(Ordering::Acquire);
        if period_ns == 0 || now_ns < due_ns || !send() {
            return;
        }
        // A failed CAS means local shutdown/restart already changed the deadline;
        // never overwrite that replacement with the old registration's schedule.
        let _ = self.next_due_ns.compare_exchange(
            due_ns,
            now_ns.saturating_add(period_ns),
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
}

struct Observer {
    target: LogicalCpuId,
}

impl ktask::TimerHandler for Observer {
    fn on_expiration(&self, control: ktask::TimerControl<'_>, _expiration: ktask::Expiration) {
        let local = local_sample();
        if local.period_ns.load(Ordering::Acquire) == 0 {
            return;
        }
        let now = khal::time::monotonic_time();
        SAMPLES[self.target.as_usize()].poll(now.as_nanos_u64_saturating(), || {
            kirq::nmi_ipi::request(self.target).is_ok()
        });
        if control.rearm(now + POLL_INTERVAL).is_err() {
            kplat::nm_irq::quiesce_periodic_nmi();
            khal::kprint_atomic!("[nmi-ipi] observer timer could not rearm; source disabled\n");
        }
    }
}

static SAMPLES: [Sample; kbuild_config::NR_CPUS] =
    [const { Sample::new() }; kbuild_config::NR_CPUS];
// Storage is allocated once per participant and retained across source restarts.
// Retention avoids reclamation while a remote observer or delayed NMI is live.
static OBSERVERS: [LazyInit<ktask::Timer<Observer>>; kbuild_config::NR_CPUS] =
    [const { LazyInit::new() }; kbuild_config::NR_CPUS];

fn local_sample() -> &'static Sample {
    &SAMPLES[CurrentCpuIf::current_cpu().as_usize()]
}

fn neighbor(cpu: LogicalCpuId) -> Option<LogicalCpuId> {
    let mut first = None;
    let mut found = false;
    let mut next = None;
    let mut count = 0;
    for_each_present_logical_cpu(|_, present, total| {
        count = total;
        first.get_or_insert(present);
        if found && next.is_none() {
            next = Some(present);
        }
        found |= present == cpu;
    });
    if count < 2 || !found {
        None
    } else {
        next.or(first)
    }
}

fn receive_sample() {
    let sample = local_sample();
    if sample.period_ns.load(Ordering::Acquire) == 0 {
        return;
    }
    let pointer = sample.callback.load(Ordering::Relaxed);
    // SAFETY: enable publishes a permanent fn() pointer before opening KIRQ
    // admission. Local shutdown/replacement cannot run over this NMI callback.
    let callback = unsafe { core::mem::transmute::<*mut (), NmiCb>(pointer) };
    callback();
}

#[kiface::provide]
impl kplat::nm_irq::PeriodicNmiSourceIf {
    fn enable_periodic_nmi(period_ns: u64, handler: NmiCb) -> bool {
        if kirq::context::is_in_nmi() || period_ns < POLL_INTERVAL.as_nanos() as u64 {
            return false;
        }
        let _guard = NoPreemptIrqSave::new();
        let cpu = CurrentCpuIf::current_cpu();
        let Some(target) = neighbor(cpu) else {
            return false;
        };
        let sample = local_sample();
        if sample.period_ns.load(Ordering::Acquire) != 0 {
            return false;
        }
        let owner = &OBSERVERS[cpu.as_usize()];
        owner.call_once(|| ktask::Timer::new(Observer { target }));
        let Some(timer) = owner.get() else {
            return false;
        };
        sample.callback.store(handler as *mut (), Ordering::Relaxed);
        if kirq::nmi_ipi::register_local(receive_sample).is_err() {
            return false;
        }
        let now = khal::time::monotonic_time();
        sample.next_due_ns.store(
            (now.as_nanos_u64_saturating()).saturating_add(period_ns),
            Ordering::Release,
        );
        sample.period_ns.store(period_ns, Ordering::Release);
        // SAFETY: runtime has initialized the local timer service; Observer is
        // nonblocking, takes no locks shared with NMI, and its node is permanent.
        if unsafe { timer.start(now + POLL_INTERVAL) }.is_err() {
            sample.period_ns.store(0, Ordering::Release);
            kirq::nmi_ipi::quiesce_local();
            return false;
        }
        true
    }

    fn quiesce_periodic_nmi() {
        let _guard = NoPreemptIrqSave::new();
        local_sample().period_ns.store(0, Ordering::Release);
        kirq::nmi_ipi::quiesce_local();
    }

    fn shutdown_periodic_nmi() -> bool {
        if kirq::context::is_in_nmi() {
            return false;
        }
        let _guard = NoPreemptIrqSave::new();
        kplat::nm_irq::quiesce_periodic_nmi();
        if let Some(timer) = OBSERVERS[CurrentCpuIf::current_cpu().as_usize()].get() {
            timer.cancel_sync();
        }
        true
    }
}

unittest::path_mod_test!(mod tests, "../ut-tests/sampling.rs");
