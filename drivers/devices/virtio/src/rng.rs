// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Interrupt-driven VirtIO RNG adapter on the transport seam.
//!
//! The device owns only business state (single-request machine, cached
//! bytes, completion wiring). Queue establishment, the device interrupt,
//! and the ISR shim dispatch belong to `VirtioDeviceOps` (M3 cut 1): the
//! retired `VirtIORng` black-box sequence (begin_init → queue(0,8) →
//! finish_init → IRQ arm, vendor device/rng.rs:36-46) is reproduced
//! event-for-event in `try_new`, pinned by the equivalence tests.

use alloc::{sync::Arc, vec};
use core::ops::Range;

use driver_base::{Device, DeviceKind, DriverError, DriverResult};
use hwrng::{HwrngDevice, completion::RngCompletion};
use kalloc_types::KBox;
use kspin::SpinNoIrq;

use crate::{
    as_driver_error,
    ops::{IrqMode, QueueSpec, VirtioDeviceOps, VirtqueueOps},
};

const MAX_REQUEST_BYTES: usize = 256;
/// Golden construction constants (vendor device/rng.rs): queue 0, depth 8,
/// and the exact supported-feature set.
const QUEUE_IDX: u16 = 0;
const QUEUE_DEPTH: u16 = 8;
/// RING_INDIRECT_DESC(28) | RING_EVENT_IDX(29) | VERSION_1(32) |
/// ACCESS_PLATFORM(33) — vendor device/common.rs:17-31.
const SUPPORTED_FEATURES: u64 = crate::features::RING_F_INDIRECT_DESC
    | crate::features::RING_F_EVENT_IDX
    | crate::features::F_VERSION_1
    | crate::features::F_ACCESS_PLATFORM;
// Compile-time pin: bits 28,29,32,33 as the raw-shift form carried.
const _: () = assert!(SUPPORTED_FEATURES == 0x3_3000_0000);
/// Caller token for the single outstanding request (the queue's pending
/// table maps it to the vring token; one request in flight by design).
const REQUEST_TOKEN: usize = 1;

enum RequestState {
    Idle,
    Pending,
    Readable(Range<usize>),
}

struct RngRequest<Q> {
    queue: Option<Q>,
    buffer: KBox<[u8]>,
    state: RequestState,
    fault: Option<DriverError>,
}

impl<Q: VirtqueueOps> RngRequest<Q> {
    /// Builds the request state; on buffer allocation failure the queue
    /// rides back to the caller for an ordered `del_vqs` teardown (no
    /// unwrap/expect on KBox construction: c7 discipline).
    fn new(queue: Q) -> Result<Self, (DriverError, Q)> {
        let buffer = match KBox::from_slice(&[0u8; MAX_REQUEST_BYTES]) {
            Ok(buffer) => buffer,
            Err(_) => return Err((DriverError::NoMemory, queue)),
        };
        Ok(Self {
            queue: Some(queue),
            buffer,
            state: RequestState::Idle,
            fault: None,
        })
    }

    fn queue_mut(&mut self) -> DriverResult<&mut Q> {
        self.queue.as_mut().ok_or(DriverError::BadState)
    }

    /// Submit one entropy buffer without waiting. Parity with the retired
    /// `request_entropy_nb`: empty buffer rejects, non-Idle keeps cached or
    /// in-flight data untouched.
    fn submit(&mut self) -> DriverResult {
        if let Some(error) = self.fault {
            return Err(error);
        }
        if !matches!(self.state, RequestState::Idle) {
            return Ok(());
        }
        // Destructure for disjoint field borrows: the queue and the buffer
        // are mutated together.
        let Self {
            queue,
            buffer,
            state,
            ..
        } = self;
        let queue = queue.as_mut().ok_or(DriverError::BadState)?;
        // SAFETY: the KBox keeps a stable address and length until get_used
        // returns this token (or del_vqs tears the queue down); Pending
        // prevents CPU reads and resubmission meanwhile.
        if unsafe { queue.add_write(&[], buffer, REQUEST_TOKEN) }.map_err(as_driver_error)? {
            queue.notify();
            *state = RequestState::Pending;
        }
        Ok(())
    }

    /// Attempts one reclamation. The ISR shim callback, never a reader,
    /// calls this. Returns true only when an outstanding request was
    /// actually reclaimed.
    fn complete(&mut self) -> DriverResult<bool> {
        if !matches!(self.state, RequestState::Pending) {
            return Ok(false);
        }
        // Two-step reclaim (seam c3b shape): peek the used head, then
        // complete it with the original slices. rng keeps a single
        // outstanding chain, so the head is always REQUEST_TOKEN.
        let Self {
            queue,
            buffer,
            state,
            fault,
        } = self;
        let queue = queue.as_mut().ok_or(DriverError::BadState)?;
        let token = match queue.peek_used() {
            Ok(Some(token)) => token,
            // A notification is only a hint; ownership stays with the device
            // until a matching used entry arrives in a later completion.
            Ok(None) => return Ok(false),
            Err(error) => {
                // Unattributable used head (WrongToken): latch the terminal
                // fault like the retired black box did.
                let error = as_driver_error(error);
                *fault = Some(error);
                return Err(error);
            }
        };
        if token != REQUEST_TOKEN {
            // Our own FIFO bookkeeping disagrees with the seam: unrepairable.
            *fault = Some(DriverError::BadState);
            return Err(DriverError::BadState);
        }
        let mut outputs: [&mut [u8]; 1] = [buffer];
        // SAFETY: the KBox keeps this exact buffer live and unaliased since
        // submission (Pending state prevents CPU reads and resubmission);
        // the slices re-presented here are the submitted ones verbatim.
        let len = match unsafe { queue.complete_used(token, &[], &mut outputs) } {
            Ok(len) => len,
            Err(error) => {
                // Used-ring contract violation: the device posted an entry we
                // cannot match. Like the retired black box, latch a terminal
                // fault; the submission stays queued for the buffer owner.
                let error = as_driver_error(error);
                *fault = Some(error);
                return Err(error);
            }
        };
        *state = RequestState::Idle;
        let len = len as usize;
        if len == 0 || len > MAX_REQUEST_BYTES {
            return Ok(true);
        }
        if fault.is_none() {
            *state = RequestState::Readable(0..len);
        }
        Ok(true)
    }

    /// Consumes cached bytes only, including retaining a short read's remainder.
    fn read(&mut self, dst: &mut [u8]) -> usize {
        if self.fault.is_some() {
            return 0;
        }
        let RequestState::Readable(remaining) = &mut self.state else {
            return 0;
        };
        let count = dst.len().min(remaining.len());
        dst[..count].copy_from_slice(&self.buffer[remaining.start..remaining.start + count]);
        remaining.start += count;
        if Range::is_empty(remaining) {
            self.state = RequestState::Idle;
        }
        count
    }
}

/// Shared between the reader path and the ISR shim callback; kept separate
/// from `VirtIoRngDev` so the shim holds only a `Weak` (no reference cycle,
/// same downgrade story the retired try_new_irq_with_dma documented).
struct RngInner<Q> {
    request: SpinNoIrq<RngRequest<Q>>,
    completion: Arc<dyn RngCompletion>,
}

impl<Q: VirtqueueOps> RngInner<Q> {
    /// One dispatched queue interrupt: reclaim and wake readers. The shim
    /// already acknowledged the device and filtered non-queue bits (Q3), so
    /// this body mirrors the retired handle() after its status gates.
    fn handle(&self) {
        let mut request = self.request.lock();
        let completed = request.complete();
        let has_fault = request.fault.is_some();
        drop(request);
        if has_fault || completed == Ok(true) {
            self.completion.notify();
        }
    }
}

/// Cross-reference slot handed to the ISR shim so it can reach the inner
/// request without keeping a strong edge (drop-order safety).
type InnerSlot<Q> = Arc<SpinNoIrq<Option<alloc::sync::Weak<RngInner<Q>>>>>;

pub struct VirtIoRngDev<D: VirtioDeviceOps> {
    inner: Arc<RngInner<D::Queue>>,
    ops: D,
}

impl<D: VirtioDeviceOps + Sync> VirtIoRngDev<D> {
    /// Establishes the device through the seam, reproducing the retired
    /// black-box order: begin_init → find_vqs(Irq) → finish_init → publish
    /// → slot handoff → arm (equivalence-pinned, design §9 amendment 5).
    pub fn try_new(mut ops: D, completion: Arc<dyn RngCompletion>) -> DriverResult<Arc<Self>> {
        ops.begin_init(SUPPORTED_FEATURES);
        let slot: InnerSlot<D::Queue> = Arc::new(SpinNoIrq::new(None));
        let weak_slot = slot.clone();
        // The shim slot wants an std Arc (irq registration contract);
        // KBox has no Arc interop, so this construction stays on Arc::new
        // and is not part of the KBox migration surface.
        let cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(inner) = weak_slot
                .lock()
                .as_ref()
                .and_then(alloc::sync::Weak::upgrade)
            {
                inner.handle();
            }
        });
        let mut queues = ops.find_vqs(&[QueueSpec {
            index: QUEUE_IDX,
            depth: QUEUE_DEPTH,
            mode: IrqMode::Irq(cb),
        }])?;
        if queues.len() != 1 {
            ops.del_vqs(queues);
            return Err(DriverError::BadState);
        }
        ops.finish_init();
        let request = match RngRequest::new(queues.pop().expect("length checked")) {
            Ok(request) => request,
            Err((error, queue)) => {
                ops.del_vqs(vec![queue]);
                return Err(error);
            }
        };
        let inner = Arc::new(RngInner {
            request: SpinNoIrq::new(request),
            completion,
        });
        // Hand the shim its weak view before arming: an interrupt that
        // arrives between registration (find_vqs) and this handoff finds an
        // empty slot and is harmlessly re-armed by the level trigger.
        *slot.lock() = Some(Arc::downgrade(&inner));
        inner.request.lock().queue_mut()?.arm_interrupt();
        Ok(Arc::new(Self { inner, ops }))
    }
}

impl<D: VirtioDeviceOps> Drop for VirtIoRngDev<D> {
    fn drop(&mut self) {
        // Take the queue out under the request lock (no reader or in-flight
        // shim can hold it afterwards), then tear it down through the shell:
        // del_vqs masks+unsets the queue and releases the device interrupt
        // when the last slot empties (remove-ordering pin, design §4).
        //
        // c8 fix (xreview L816698f7): when a request is still in flight,
        // the entropy buffer belongs to the DEVICE until it relinquishes
        // it. Freeing the KBox while the chain is published lets the
        // device write recycled memory (and leaks the DMA mapping).
        // Order: mask, device reset (relinquish), detach the chain
        // (recycle + unshare), only then drop the queue and buffer.
        let mut request = self.inner.request.lock();
        let Some(mut queue) = request.queue.take() else {
            return;
        };
        queue.mask_interrupt();
        if matches!(request.state, RequestState::Pending) {
            self.ops.reset();
            let empty_in: [&[u8]; 0] = [];
            let mut outputs: [&mut [u8]; 1] = [&mut request.buffer];
            // SAFETY: the completed reset stopped device access; the
            // presented segment is the exact one published under
            // REQUEST_TOKEN (chain-reuse invariant).
            let _ = unsafe { queue.discard_chain(REQUEST_TOKEN, &empty_in, &mut outputs) };
        }
        drop(request);
        self.ops.del_vqs(vec![queue]);
    }
}

impl<D: VirtioDeviceOps + Sync> Device for VirtIoRngDev<D> {
    fn name(&self) -> &str {
        "virtio-rng"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Hwrng
    }
}

impl<D: VirtioDeviceOps + Sync> HwrngDevice for VirtIoRngDev<D> {
    fn is_failed(&self) -> bool {
        self.inner.request.lock().fault.is_some()
    }

    fn read(&self, buf: &mut [u8]) -> DriverResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut result = Ok(0);
        self.inner.completion.wait_until(&mut || {
            let mut request = self.inner.request.lock();
            let count = request.read(buf);
            if count > 0 {
                result = Ok(count);
                return true;
            }
            if let Err(error) = request.submit() {
                result = Err(error);
                drop(request);
                self.inner.completion.notify();
                return true;
            }
            false
        })?;
        result
    }
}

unittest::path_mod_test!(rng_unittest, "../ut-tests/rng_unittest.rs");
