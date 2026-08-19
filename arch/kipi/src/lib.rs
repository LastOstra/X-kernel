// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! X-Kernel Inter-Processor Communication (IPC) API
//!
//! This module provides a lightweight abstraction for CPU-to-CPU communication
//! using Inter-Processor Interrupts (IPI). It maintains per-CPU callback queues,
//! dispatches generic callbacks from the shared IPI handler, hosts the TLB
//! shootdown protocol used by page-table updates, and coordinates confirmed
//! stop requests for terminal system transitions.
//!
//! ## Safety
//!
//! All callbacks must be `Send` as they execute on different CPUs.

#![cfg_attr(not(test), no_std)]

#[macro_use]
extern crate log;
extern crate alloc;

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kbuild_config::IPI_IRQ;
use kcpu_id_map::{KCpuMask, KCpuMaskExt, LogicalCpuId, for_each_present_logical_cpu, raw_cpu_id};
use khal::percpu::this_cpu_id;
use kirq::TargetCpu as IpiTarget;
use kspin::{NoPreempt, SpinNoIrq};
use ktime_types::TimeSpan;
use lazyinit::LazyInit;

mod event;
mod icache;
mod queue;
pub mod tlb;

pub use event::{Callback, MulticastCallback};
use queue::IpiEventQueue;

/// Result type for IPI operations
pub type Result<T> = core::result::Result<T, KipiError>;

/// Error types for IPI operations
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KipiError {
    /// Invalid CPU ID (exceeds system CPU count)
    InvalidCpuId,
    /// Target CPU exists in the logical CPU map but has not initialized its local IPI queue yet.
    TargetCpuNotReady,
    /// Queue full (too many pending callbacks)
    QueueFull,
    /// Callback execution failed
    CallbackFailed,
}

impl core::fmt::Display for KipiError {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self {
            Self::InvalidCpuId => write!(f, "Invalid CPU ID"),
            Self::TargetCpuNotReady => write!(f, "Target CPU is not ready for IPI"),
            Self::QueueFull => write!(f, "IPI queue full"),
            Self::CallbackFailed => write!(f, "Callback execution failed"),
        }
    }
}

#[percpu::def_percpu]
static IPI_EVENT_QUEUE: LazyInit<SpinNoIrq<IpiEventQueue>> = LazyInit::new();

static IPI_QUEUE_READY: [AtomicBool; kbuild_config::NR_CPUS] =
    [const { AtomicBool::new(false) }; kbuild_config::NR_CPUS];

const CPU_STOP_NO_INITIATOR: usize = kbuild_config::NR_CPUS;
const CPU_STOP_TIMEOUT: TimeSpan = TimeSpan::from_secs(1);

/// The sole CPU allowed to coordinate the terminal stop protocol.
///
/// `CPU_STOP_NO_INITIATOR` means that the protocol has not started. Once a
/// logical CPU ID is published, every other CPU treats the shared IPI as a
/// stop request before processing ordinary IPI work.
static CPU_STOP_INITIATOR: AtomicUsize = AtomicUsize::new(CPU_STOP_NO_INITIATOR);

#[inline]
fn is_ipi_queue_ready(cpu_id: LogicalCpuId) -> bool {
    IPI_QUEUE_READY[cpu_id.as_usize()].load(Ordering::Acquire)
}

/// Initializes the current CPU's local IPI event queue.
///
/// This must run on every CPU before that CPU can receive callbacks through
/// [`run_on_cpu`] or either broadcast API.
pub fn init() {
    let cpu_id = this_cpu_id();
    IPI_EVENT_QUEUE.with_current(|ipi_queue| {
        ipi_queue.init_once(SpinNoIrq::new(IpiEventQueue::default()));
    });
    IPI_QUEUE_READY[cpu_id.as_usize()].store(true, Ordering::Release);
}

/// Stops every initialized CPU except the caller and waits for confirmation.
///
/// This is the SMP terminal boundary used before a system halt or power-off.
/// Each target acknowledges by withdrawing its IPI queue readiness before
/// entering the architecture CPU-stop operation. The caller waits for those
/// acknowledgments for up to one second and logs any target that remains
/// active, matching Linux's best-effort `smp_send_stop()` contract.
///
/// The caller remains pinned to one CPU for the complete protocol. Targets
/// observe the terminal request before TLB shootdowns or queued callbacks, so
/// the stop path does not allocate or wait behind ordinary IPI work.
///
/// The operation is one-shot: after it starts, stopped CPUs cannot be brought
/// back through `kipi`, and later callers return without sending another stop
/// request. It must only be called from a terminal system-transition path after
/// new cross-CPU work has been prevented. It does not stop the calling CPU.
pub fn stop_other_cpus() {
    let _no_preempt = NoPreempt::new();
    let current_cpu_id = this_cpu_id();
    if CPU_STOP_INITIATOR
        .compare_exchange(
            CPU_STOP_NO_INITIATOR,
            current_cpu_id.as_usize(),
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return;
    }

    let mut target_cpus = KCpuMask::new();

    for_each_present_logical_cpu(|_, cpu_id, _| {
        if cpu_id == current_cpu_id || !is_ipi_queue_ready(cpu_id) {
            return;
        }

        target_cpus.set_logical(cpu_id, true);
    });

    if target_cpus.is_empty() {
        return;
    }

    info!("Stopping other CPUs");
    for target_cpu in target_cpus.iter_logical() {
        kirq::notify_cpu(IPI_IRQ, IpiTarget::Specific(target_cpu.as_usize()));
    }

    let deadline = khal::time::monotonic_time() + CPU_STOP_TIMEOUT;
    while target_cpus.iter_logical().any(is_ipi_queue_ready) {
        if khal::time::monotonic_time() >= deadline {
            for target_cpu in target_cpus
                .iter_logical()
                .filter(|cpu_id| is_ipi_queue_ready(*cpu_id))
            {
                warn!(
                    "CPU {} did not stop within one second",
                    target_cpu.as_usize()
                );
            }
            return;
        }
        core::hint::spin_loop();
    }
}

fn stop_current_cpu() -> ! {
    let current_cpu_id = this_cpu_id();
    IPI_QUEUE_READY[current_cpu_id.as_usize()].store(false, Ordering::Release);
    karch::stop_cpu()
}

#[inline]
fn is_cpu_stop_requested(cpu_id: LogicalCpuId) -> bool {
    let initiator = CPU_STOP_INITIATOR.load(Ordering::Acquire);
    initiator != CPU_STOP_NO_INITIATOR && initiator != cpu_id.as_usize()
}

/// Executes a callback on the specified destination CPU via IPI.
///
/// If `dest_cpu` is the current CPU, the callback runs synchronously in the
/// caller's current context. Otherwise it is queued onto the target CPU and
/// later runs from that CPU's shared IPI handler.
///
/// Callbacks must therefore be valid for the target execution context. In
/// particular, remotely executed callbacks must not rely on sleeping or other
/// process-context-only behavior unless the caller has arranged for that to be
/// safe in the target CPU's IPI handler.
///
/// # Notes
///
/// The callback must be `Send` because it may execute on a different CPU.
///
/// # Errors
///
/// Returns `KipiError::InvalidCpuId` if `dest_cpu` is outside the configured
/// range or does not belong to a present logical CPU.
///
/// Returns `KipiError::TargetCpuNotReady` if the destination CPU exists but
/// has not finished initializing its local IPI queue.
pub fn run_on_cpu<T: Into<Callback>>(dest_cpu: LogicalCpuId, callback: T) -> Result<()> {
    let cpu_num = kbuild_config::NR_CPUS;
    let dest_cpu_index = dest_cpu.as_usize();

    // Error handling: check CPU ID validity
    if dest_cpu_index >= cpu_num {
        error!("Invalid CPU ID: {} (max: {})", dest_cpu_index, cpu_num - 1);
        return Err(KipiError::InvalidCpuId);
    }

    if raw_cpu_id(dest_cpu).is_none() {
        error!(
            "CPU {} is not present in the logical CPU map",
            dest_cpu_index
        );
        return Err(KipiError::InvalidCpuId);
    }

    debug!("Send IPI event to CPU {}", dest_cpu_index);

    if dest_cpu == this_cpu_id() {
        // Execute callback on current CPU immediately
        callback.into().call();
    } else {
        if !is_ipi_queue_ready(dest_cpu) {
            error!(
                "CPU {} has not initialized its IPI queue yet",
                dest_cpu_index
            );
            return Err(KipiError::TargetCpuNotReady);
        }
        // SAFETY: `dest_cpu` was validated as present in the logical CPU map,
        // and `is_ipi_queue_ready(dest_cpu)` proves the target CPU has already
        // initialized its local per-CPU queue storage.
        unsafe { IPI_EVENT_QUEUE.remote_ref_raw(dest_cpu_index) }
            .lock()
            .push(this_cpu_id(), callback.into());
        kirq::notify_cpu(IPI_IRQ, IpiTarget::Specific(dest_cpu_index));
    }

    Ok(())
}

/// Executes a callback on all other CPUs via IPI.
///
/// The current CPU runs the callback immediately; all other CPUs receive it
/// through their IPI event queues.
///
/// Use this variant when the current CPU may execute the callback in ordinary
/// task context but the other CPUs may execute it in IPI interrupt context.
pub fn run_on_each_cpu<T: Into<MulticastCallback>>(callback: T) -> Result<()> {
    debug!("Send IPI event to all other CPUs");
    let current_cpu_id = this_cpu_id();
    let callback = callback.into();

    validate_broadcast_targets(current_cpu_id, false)?;

    // Execute callback on current CPU immediately
    callback.clone().call();

    // Push the callback to all other CPUs' IPI event queues
    enqueue_broadcast_to_others(current_cpu_id, &callback);

    // Send IPI to all other CPUs to trigger their callbacks
    kirq::notify_cpu(
        IPI_IRQ,
        IpiTarget::AllButSelf {
            me: current_cpu_id.as_usize(),
            total: kcpu_id_map::nr_cpus(),
        },
    );

    Ok(())
}

/// Executes a callback on every CPU from the IPI handler context.
///
/// Unlike [`run_on_each_cpu`], the current CPU also receives the callback
/// through its local IPI queue instead of running it immediately.
///
/// Use this variant when all CPUs, including the caller, must observe the same
/// IPI-handler execution context.
pub fn run_on_each_cpu_via_ipi<T: Into<MulticastCallback>>(callback: T) -> Result<()> {
    debug!("Send IPI event to every CPU, including self");
    let current_cpu_id = this_cpu_id();
    let callback = callback.into();

    validate_broadcast_targets(current_cpu_id, true)?;

    // Push to current CPU's queue so it runs from IPI context too
    // SAFETY: this runs on the current CPU, whose local per-CPU queue storage
    // has already been initialized before cross-CPU IPI use is allowed.
    unsafe { IPI_EVENT_QUEUE.current_ref_mut_raw() }
        .lock()
        .push(current_cpu_id, callback.clone().into_unicast());

    enqueue_broadcast_to_others(current_cpu_id, &callback);

    kirq::notify_cpu(IPI_IRQ, IpiTarget::Self_);
    kirq::notify_cpu(
        IPI_IRQ,
        IpiTarget::AllButSelf {
            me: current_cpu_id.as_usize(),
            total: kcpu_id_map::nr_cpus(),
        },
    );

    Ok(())
}

fn validate_broadcast_targets(current_cpu_id: LogicalCpuId, include_self: bool) -> Result<()> {
    if include_self && !is_ipi_queue_ready(current_cpu_id) {
        error!(
            "CPU {} has not initialized its local IPI queue yet",
            current_cpu_id.as_usize()
        );
        return Err(KipiError::TargetCpuNotReady);
    }

    let mut not_ready_cpu = None;
    for_each_present_logical_cpu(|_, cpu_id, _| {
        if not_ready_cpu.is_some() {
            return;
        }
        if cpu_id != current_cpu_id && !is_ipi_queue_ready(cpu_id) {
            not_ready_cpu = Some(cpu_id);
        }
    });
    if let Some(cpu_id) = not_ready_cpu {
        error!(
            "CPU {} has not initialized its IPI queue yet",
            cpu_id.as_usize()
        );
        return Err(KipiError::TargetCpuNotReady);
    }
    Ok(())
}

fn enqueue_broadcast_to_others(current_cpu_id: LogicalCpuId, callback: &MulticastCallback) {
    for_each_present_logical_cpu(|_, cpu_id, _| {
        if cpu_id != current_cpu_id {
            // SAFETY: `validate_broadcast_targets` already ensured every
            // destination present CPU has initialized its local per-CPU queue
            // storage before any enqueue happens.
            unsafe { IPI_EVENT_QUEUE.remote_ref_raw(cpu_id.as_usize()) }
                .lock()
                .push(current_cpu_id, callback.clone().into_unicast());
        }
    });
}

/// The handler for IPI events. Retrieves events from the queue and executes callbacks.
///
/// This function is called in interrupt context. Callbacks must not sleep or
/// panic; `kipi` does not attempt to recover a callback failure in hardirq
/// context.
///
/// Terminal CPU-stop requests are handled before any recoverable IPI work.
/// Otherwise, TLB shootdowns are processed before generic queued callbacks so
/// that page-table coherency work is not delayed behind ordinary cross-CPU
/// events.
pub fn ipi_handler() {
    // Stop is a terminal protocol and must not wait behind queued work.
    if is_cpu_stop_requested(this_cpu_id()) {
        stop_current_cpu();
    }

    // Process TLB shootdown requests before handling generic callbacks.
    tlb::handle_shootdown();

    // SAFETY: the handler runs on the current CPU and only accesses that CPU's
    // already-initialized local IPI queue.
    while let Some((src_cpu_id, callback)) = unsafe { IPI_EVENT_QUEUE.current_ref_mut_raw() }
        .lock()
        .pop_one()
    {
        debug!("Received IPI event from CPU {}", src_cpu_id.as_usize());

        callback.call();
    }
}

#[cfg(unittest)]
mod tests;
