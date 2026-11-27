// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Boot-only hardware integration probe, separate from deterministic unit tests.
//! The QEMU runner supplies the overall timeout. Completion depends on actual
//! peer timer IRQs and NMI delivery; there is no timing/throughput assertion.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kcpu_id_map::{LogicalCpuId, for_each_present_logical_cpu};

static SAMPLES: [AtomicUsize; kbuild_config::NR_CPUS] =
    [const { AtomicUsize::new(0) }; kbuild_config::NR_CPUS];
static BAD_CONTEXT: AtomicBool = AtomicBool::new(false);
static QUEUED: [AtomicBool; kbuild_config::NR_CPUS] =
    [const { AtomicBool::new(false) }; kbuild_config::NR_CPUS];
static WORK_DONE: [AtomicBool; kbuild_config::NR_CPUS] =
    [const { AtomicBool::new(false) }; kbuild_config::NR_CPUS];
static WORK: [kirq::irq_work::IrqWork; kbuild_config::NR_CPUS] =
    [const { kirq::irq_work::IrqWork::new(work_done) }; kbuild_config::NR_CPUS];

/// Records one ordinary-IRQ handoff.
///
/// # Safety
/// Invoke only as the local irq_work callback after detaching this permanent
/// one-shot node, with ordinary hardirq context and CPU pinning retained.
unsafe fn work_done(_work: core::ptr::NonNull<kirq::irq_work::IrqWork>) {
    if kirq::context::is_in_nmi() || !kirq::context::is_in_hardirq() {
        BAD_CONTEXT.store(true, Ordering::Relaxed);
    }
    WORK_DONE[khal::percpu::this_cpu_id().as_usize()].store(true, Ordering::Release);
}

fn observe() {
    if !kirq::context::is_in_nmi() || karch::local_irq_enabled() {
        BAD_CONTEXT.store(true, Ordering::Relaxed);
    }
    let cpu = khal::percpu::this_cpu_id().as_usize();
    if !QUEUED[cpu].swap(true, Ordering::Relaxed) {
        let work = core::ptr::NonNull::from(&WORK[cpu]);
        // SAFETY: the CAS gives this CPU's permanent node one submission for
        // the entire probe; storage is never moved/freed. The callback only
        // publishes a completion in ordinary hardirq context.
        if unsafe { kirq::irq_work::queue(work) }.is_err() {
            BAD_CONTEXT.store(true, Ordering::Relaxed);
        }
    }
    // Release publishes the context observation to the waiting integration probe.
    SAMPLES[khal::percpu::this_cpu_id().as_usize()].fetch_add(1, Ordering::Release);
}

fn on_each(mut operation: impl FnMut(LogicalCpuId)) {
    for_each_present_logical_cpu(|_, cpu, _| operation(cpu));
}

fn set_enabled(enabled: bool) {
    on_each(|cpu| {
        kipi::run_on_cpu_sync(cpu, move || {
            let result = if enabled {
                khal::nmi::enable_periodic_nmi(20_000_000, observe)
            } else {
                khal::nmi::shutdown_periodic_nmi()
            };
            assert!(result, "periodic NMI IPI integration lifecycle failed");
        })
        .expect("initialized integration CPU accepts synchronous IPI");
    });
}

/// Runs after all CPU services are ready, before the unit-test runner starts.
/// Restores all source admission and timers to disabled before returning.
pub(super) fn run() {
    let cpu = khal::percpu::this_cpu_id();
    let mut peer = None;
    on_each(|candidate| {
        if candidate != cpu && peer.is_none() {
            peer = Some(candidate);
        }
    });
    let Some(peer) = peer else {
        assert!(!khal::nmi::enable_periodic_nmi(20_000_000, observe));
        khal::kprint_atomic!("NMI_IPI_PROBE: single-CPU source rejected\n");
        return;
    };

    for _ in 0..2 {
        set_enabled(true);
        kipi::run_on_cpu_sync(peer, move || {
            // The ordinary IPI callback retains IF=0. Its next sample therefore
            // requires a neighbor timer and actual nonmaskable remote delivery.
            assert!(!karch::local_irq_enabled());
            let before = SAMPLES[peer.as_usize()].load(Ordering::Acquire);
            while SAMPLES[peer.as_usize()].load(Ordering::Acquire) == before {
                core::hint::spin_loop();
            }
            assert!(!BAD_CONTEXT.load(Ordering::Relaxed));
        })
        .expect("prepared peer runs the masked-IRQ integration probe");
        on_each(|cpu| {
            while !WORK_DONE[cpu.as_usize()].load(Ordering::Acquire) {
                ktask::yield_now();
            }
        });
        assert!(!BAD_CONTEXT.load(Ordering::Relaxed));
        set_enabled(false);
        assert!(kirq::nmi_ipi::request(peer).is_err());
    }
    khal::kprint_atomic!("NMI_IPI_PROBE: peer sampling with IRQs masked and restart passed\n");
}
