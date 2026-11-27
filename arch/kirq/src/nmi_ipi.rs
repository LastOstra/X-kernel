// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! CPU-local NMI IPI admission and dispatch, independent of periodic producers.
//!
//! The irqchip supplies a bounded transport. A request first publishes pending
//! work, then rings the target's NMI doorbell. Delivery is coalesced, carries no
//! ordinary IRQ completion cookie, and may also be noticed by another NMI.
//! Code pointers are permanent; registration and shutdown run locally outside
//! NMI, so callback replacement never races a live callback on that CPU.

use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use kcpu_id_map::LogicalCpuId;
use kerrno::{KError, KResult};
use kiface_cpu_api::CurrentCpuIf;
use kspin::NoPreemptIrqSave;

const ENABLED: u64 = 1;
const PENDING: u64 = 2;
const EPOCH_STEP: u64 = 4;

/// Architecture transport for an NMI IPI, separate from ordinary IRQ promotion.
#[kiface::interface]
pub trait NmiIpiTransportIf {
    /// Validates local entry/controller readiness without starting a producer.
    /// Called pinned with IRQs masked outside NMI. No allocation or waiting.
    fn prepare_local() -> bool;

    /// Sends to a validated, locally registered target. Called pinned with
    /// ordinary IRQs masked. Must not wait for an interrupted software owner.
    /// An error can mean delivery is still pending; it never cancels the request.
    ///
    /// # Safety
    /// Retain an initialized, pinned sender with IRQs masked outside NMI. The
    /// target must have published NMI entry readiness and mailbox registration.
    unsafe fn send(target: LogicalCpuId) -> KResult<()>;
}

struct Mailbox {
    state: AtomicU64,
    handler: AtomicPtr<()>,
}

impl Mailbox {
    const fn new() -> Self {
        Self {
            state: AtomicU64::new(0),
            handler: AtomicPtr::new(core::ptr::null_mut()),
        }
    }

    fn activate(&self, handler: fn()) -> KResult<()> {
        let state = self.state.load(Ordering::Acquire);
        if state & ENABLED != 0 {
            return Err(KError::AlreadyExists);
        }
        // Local management is serialized with callback execution by CPU/IRQ
        // exclusion. Release admission publishes this permanent code pointer.
        self.handler.store(handler as *mut (), Ordering::Relaxed);
        self.state
            .store(state.wrapping_add(EPOCH_STEP) | ENABLED, Ordering::Release);
        Ok(())
    }

    fn deactivate(&self) {
        // One atomic change closes admission, discards pending work and changes
        // the epoch. A sender that sampled the old registration cannot revive it.
        let _ = self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                Some((state & !(ENABLED | PENDING)).wrapping_add(EPOCH_STEP))
            });
    }

    fn publish(&self, observed: u64) -> KResult<()> {
        if observed & ENABLED == 0 {
            return Err(KError::BadState);
        }
        self.state
            .compare_exchange(
                observed,
                observed | PENDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| ())
            .map_err(|_| KError::ResourceBusy)
    }

    fn take_pending(&self) -> bool {
        // Acquire pairs with registration/request publication. The pending bit
        // is consumed before the callback, allowing another arrival to latch work.
        self.state.fetch_and(!PENDING, Ordering::AcqRel) & (ENABLED | PENDING) == ENABLED | PENDING
    }
}

static MAILBOXES: [Mailbox; kbuild_config::NR_CPUS] =
    [const { Mailbox::new() }; kbuild_config::NR_CPUS];

fn local_mailbox() -> &'static Mailbox {
    &MAILBOXES[CurrentCpuIf::current_cpu().as_usize()]
}

/// Installs a local NMI IPI callback and opens admission.
///
/// Call on each participating initialized CPU in task/ordinary IRQ context.
/// The callback must be nonblocking, allocation-free and NMI-safe. Registration
/// owns no captured resources; the function's code lives for the kernel lifetime.
/// Returns AlreadyExists if armed, or OperationNotSupported without a transport.
pub fn register_local(handler: fn()) -> KResult<()> {
    if crate::context::is_in_nmi() {
        return Err(KError::BadState);
    }
    let _guard = NoPreemptIrqSave::new();
    if !NmiIpiTransportIf::prepare_local() {
        return Err(KError::OperationNotSupported);
    }
    local_mailbox().activate(handler)
}

/// Closes local admission and discards queued work, including from terminal NMI.
///
/// The caller must remain pinned. Outside NMI, local CPU execution excludes any
/// live callback; in NMI this only quiesces future dispatch and does not end the
/// current callback. A later restart must be serialized outside NMI.
pub fn quiesce_local() {
    let _guard = NoPreemptIrqSave::new();
    local_mailbox().deactivate();
}

/// Publishes one coalesced callback request and attempts its NMI doorbell.
///
/// Task and ordinary IRQ context are supported. Hardware errors leave the request
/// pending, and a later call retries the doorbell even when already pending.
/// This is submission, not acknowledgment. Remote registration is revalidated
/// atomically; callers need no lock shared with the interrupted target.
pub fn request(target: LogicalCpuId) -> KResult<()> {
    if crate::context::is_in_nmi() {
        return Err(KError::OperationNotSupported);
    }
    let _guard = NoPreemptIrqSave::new();
    let mailbox = MAILBOXES
        .get(target.as_usize())
        .ok_or(KError::InvalidInput)?;
    let state = mailbox.state.load(Ordering::Acquire);
    mailbox.publish(state)?;
    // SAFETY: the guard pins this initialized sender with IRQs masked outside
    // NMI. Successful publication observed the target's registered NMI entry;
    // concurrent close suppresses callbacks without removing its entry/stack.
    unsafe { NmiIpiTransportIf::send(target) }
}

/// Consumes a pending native NMI IPI without ordinary IRQ ACK/EOI.
///
/// # Safety
/// Called only for an actual architecture NMI, inside KIRQ's NMI scope on an
/// initialized, pinned CPU with IRQs masked. The irqchip retains responsibility
/// for acknowledging any other source sharing that architectural entry.
pub unsafe fn dispatch() {
    let mailbox = local_mailbox();
    if mailbox.take_pending() {
        let pointer = mailbox.handler.load(Ordering::Relaxed);
        // SAFETY: enabled admission published a non-null fn() code pointer.
        // Management cannot replace it while this CPU executes the callback.
        let handler = unsafe { core::mem::transmute::<*mut (), fn()>(pointer) };
        handler();
    }
}

unittest::path_mod_test!(mod tests, "../ut-tests/nmi_ipi.rs");
