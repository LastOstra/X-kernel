// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! VirtIO 9p driver adapter on the transport seam (c5).
//!
//! The 9p transport is Polled by contract (request/response synchronous):
//! this adapter is the FIRST PRODUCTION consumer of `IrqMode::Polled`
//! (c5 ruling note) — no device interrupt is ever registered here, the
//! wait loop spins the used ring directly (vendor `add_notify_wait_pop`
//! shape reproduced through the seam primitives: add_chain + notify +
//! poll peek/complete).

use alloc::string::String;
use core::hint::spin_loop;

use driver_base::{Device, DeviceKind, DriverError, DriverResult};
use kspin::SpinNoIrq;

use crate::{
    as_driver_error,
    ops::{IrqMode, QueueSpec, VirtioDeviceOps, VirtqueueOps},
};

/// Queue depth and layout (vendor device/virtio_9p.rs:10-12 parity).
pub const P9_QUEUE_DEPTH: usize = 16;
const QUEUE_9P: u16 = 0;
const QUEUE_SIZE_9P: usize = P9_QUEUE_DEPTH;
/// 9p message header: size (4) + type (1) + tag (2).
const P9_HEADER_SIZE: usize = 7;
/// The single synchronous request token.
const REQ_TOKEN: usize = 0;
/// Feature set (vendor virtio_9p.rs:13-16).
const SUPPORTED_FEATURES: u64 = crate::features::RING_F_INDIRECT_DESC
    | crate::features::RING_F_EVENT_IDX
    | crate::features::F_VERSION_1
    | crate::features::F_ACCESS_PLATFORM;
// Compile-time pin: bits 28,29,32,33 as the raw-shift form carried.
const _: () = assert!(SUPPORTED_FEATURES == 0x3_3000_0000);
/// Config space (vendor read_mount_tag parity): tag_len u16@0, tag bytes@2.
const CFG_TAG_LEN: usize = 0;
const CFG_TAG_BYTES: usize = 2;

/// 9P-over-VirtIO device operations.
///
/// Defines the abstract interface used by the 9P filesystem layer so that the
/// concrete `VirtIo9pDev<H, T>` does not have to leak through subsystem APIs.
pub trait Virtio9pDevice: Device {
    /// Returns the mount tag reported by the device.
    fn mount_tag(&self) -> String;

    /// Sends a raw 9p request and waits for the response.
    fn request(&self, req: &[u8], resp: &mut [u8]) -> DriverResult<usize>;
}

/// The VirtIO 9p device driver.
///
/// Wraps `VirtIO9p` from `virtio-drivers` and implements the
/// [`Virtio9pDevice`] trait, providing a simple request/response
/// interface for 9p filesystem protocol communication between guest and host.
///
/// # Type Parameters
///
/// - `H` - VirtIO HAL implementation for DMA allocation.
/// - `T` - Transport layer (MMIO or PCI).
///
/// # Example
///
/// ```ignore
/// use virtio::Virtio9pDevice;
/// let (kind, transport, irq) = virtio::probe_pci_device::<HalImpl, _>(...).unwrap();
/// let mut dev = VirtIo9pDev::<HalImpl, _>::try_new(transport)?;
/// let tag = dev.mount_tag();
/// let mut resp = [0u8; 256];
/// let n = dev.request(&req_buf, &mut resp)?;
/// ```
/// Seam state for the synchronous loop: the queue handle and its owning
/// implementation under one lock (same composition shape as blk/net
/// DeviceState — the queue must not be separable from the ops that
/// established it).
struct Inner9p<D: VirtioDeviceOps> {
    queue: D::Queue,
    ops: D,
}

pub struct VirtIo9pDev<D: VirtioDeviceOps> {
    inner: SpinNoIrq<Inner9p<D>>,
    mount_tag: String,
}

// SAFETY: VirtIo9pDev serializes access to the seam through its own
// `SpinNoIrq` lock; the implementation types are Send behind that lock.
unsafe impl<D: VirtioDeviceOps> Send for VirtIo9pDev<D> {}
// SAFETY: shared references funnel all device interaction through the
// `SpinNoIrq` lock, preserving synchronized access.
unsafe impl<D: VirtioDeviceOps> Sync for VirtIo9pDev<D> {}

impl<D: VirtioDeviceOps> VirtIo9pDev<D> {
    /// Creates a new driver instance and initializes the device.
    ///
    /// The queue is established through `find_vqs` in **Polled** mode —
    /// no interrupt registration (first production user of that shape).
    ///
    /// # Errors
    ///
    /// Returns `DriverError` if initialization fails (negotiation, queue
    /// establishment, malformed mount tag in config space).
    pub fn try_new(mut ops: D) -> DriverResult<Self> {
        ops.begin_init(SUPPORTED_FEATURES);
        let mut queues = ops.find_vqs(&[QueueSpec {
            index: QUEUE_9P,
            depth: QUEUE_SIZE_9P as u16,
            mode: IrqMode::Polled,
        }])?;
        if queues.len() != 1 {
            ops.del_vqs(queues);
            return Err(DriverError::BadState);
        }
        // The queue handle rides inside the ops implementation for the
        // synchronous wait loop; take ownership by re-establishing is not
        // possible (single establishment), so the queue is stored beside
        // the ops (Polled mode: no shim callback references it).
        let queue = queues.pop().expect("length checked");
        ops.finish_init();
        let inner = Inner9p { queue, ops };
        // mount tag (vendor read_mount_tag parity — r7b/xreview
        // Lc74b45226: the whole tag is sampled generation-stably like
        // the vendor's read_consistent wrapper, no claim without code).
        let mount_tag = {
            let ops_ref = &inner.ops;
            crate::read_config_stable(ops_ref, || {
                // SAFETY: offset 0 is the config's tag_len field
                // (spec §5.9, in-bounds aligned u16 before tag bytes).
                let tag_len = unsafe { ops_ref.read_config::<u16>(CFG_TAG_LEN) }?;
                let mut bytes = alloc::vec::Vec::with_capacity(tag_len as usize);
                for idx in 0..tag_len as usize {
                    // SAFETY: offset 2+idx stays inside the device tag
                    // field while idx < tag_len (spec §5.9 layout).
                    let b: u8 = unsafe { ops_ref.read_config(CFG_TAG_BYTES + idx) }?;
                    bytes.push(b);
                }
                String::from_utf8(bytes).map_err(|_| virtio_drivers::Error::InvalidParam)
            })
            .map_err(as_driver_error)?
        };
        if mount_tag.is_empty() {
            let Inner9p { queue, mut ops } = inner;
            ops.del_vqs(alloc::vec::Vec::from([queue]));
            return Err(DriverError::InvalidInput);
        }
        Ok(Self {
            inner: SpinNoIrq::new(inner),
            mount_tag,
        })
    }

    /// Returns the mount tag reported by the device.
    pub fn mount_tag(&self) -> String {
        self.mount_tag.clone()
    }
}

impl<D: VirtioDeviceOps> Virtio9pDevice for VirtIo9pDev<D> {
    fn mount_tag(&self) -> String {
        self.mount_tag.clone()
    }

    /// Sends a raw 9p request and waits synchronously for the response.
    ///
    /// Reproduction of the vendor `add_notify_wait_pop` semantics through
    /// the seam (submit one readable + receive one writable, spin-poll the
    /// used ring — this is the production Polled path, first consumer):
    /// the response size from the 9p header must equal the used length,
    /// a mismatch is a device contract violation (IoError like vendor).
    ///
    /// # Errors
    ///
    /// Returns `DriverError` if the request fails (device error, buffer
    /// too small, size/used-length mismatch).
    fn request(&self, req: &[u8], resp: &mut [u8]) -> DriverResult<usize> {
        if req.is_empty() || resp.len() < P9_HEADER_SIZE {
            return Err(DriverError::InvalidInput);
        }
        let inner = &mut *self.inner.lock();
        let mut outputs: [&mut [u8]; 1] = [resp];
        // A prior request must have retired (synchronous by contract).
        if inner.queue.peek_used().map_err(as_driver_error)?.is_some() {
            return Err(DriverError::BadState);
        }
        // SAFETY: resp is borrowed for exactly this call (synchronous
        // wait below keeps it live until the token retires).
        unsafe { inner.queue.add_chain(&[req], &mut outputs, REQ_TOKEN) }
            .map_err(as_driver_error)?;
        inner.queue.notify();
        // Spin until the device posts our token (vendor wait parity). The
        // loop is cancel-free by design: callers are mount-path task
        // context with no timeout contract yet (recorded, c5).
        loop {
            let ready = inner.queue.peek_used().map_err(as_driver_error)?;
            match ready {
                Some(REQ_TOKEN) => break,
                Some(other) => {
                    // Unattributable head while ours pending: leave both
                    // chains to the (impossible-by-contract) next caller
                    // and surface a device fault.
                    log::error!("virtio-9p: unexpected used token {other}");
                    return Err(DriverError::Io);
                }
                None => spin_loop(),
            }
        }
        let mut outputs: [&mut [u8]; 1] = [resp];
        // SAFETY: outputs re-present the exact submitted buffer under the
        // matching token (chain-reuse invariant; the spin above proved the
        // head is ours).
        let used_len = unsafe { inner.queue.complete_used(REQ_TOKEN, &[req], &mut outputs) }
            .map_err(as_driver_error)?;
        let header_size = u32::from_le_bytes([resp[0], resp[1], resp[2], resp[3]]);
        if header_size != used_len {
            log::warn!("virtio-9p: response header size {header_size} != used length {used_len}");
            return Err(DriverError::Io);
        }
        Ok(used_len as usize)
    }
}

impl<D: VirtioDeviceOps> Device for VirtIo9pDev<D> {
    fn name(&self) -> &str {
        "virtio-9p"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Fs9p
    }
}

unittest::path_mod_test!(virtio_9p_unittest, "../ut-tests/virtio_9p_unittest.rs");
