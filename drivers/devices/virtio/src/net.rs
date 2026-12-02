// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! VirtIO network driver adapter on the transport seam (c4).
//!
//! The device runs on [`VirtioDeviceOps`]: queues established through
//! `find_vqs` (rx carries the NAPI wake callback — the shell registers the
//! device interrupt once, D2; the legacy global
//! `REGISTERED_NET_IRQS`/`NET_IRQ_GUARDS`/`handle_virtio_net_irq` dispatch
//! table is retired with this knife), packet chains through the degenerate
//! chain shapes (rx = one writable segment, tx = one readable segment; the
//! virtio-net header lives INSIDE the buffer prefix per spec §5.1.6, not as
//! its own descriptor).
//!
//! Per-queue interrupt suppression is the vring flag
//! (`arm_interrupt`/`mask_interrupt`; two-mechanism division documented on
//! the trait): NAPI entry masks rx, the poll loop re-arms. The device-level
//! ISR acknowledge stays the shim's duty.
//!
//! # Lock ordering (uniform across this file)
//!
//! `device` (SpinNoIrq: queues + ops) nests `bufs` (SpinNoPreempt: slot
//! bookkeeping) — NEVER the reverse. The hard-IRQ rx callback takes neither
//! (it only wakes the scheduler); task `recv()` holding `bufs` never takes
//! `device` outside this order.

use alloc::{sync::Arc, vec::Vec};

use driver_base::{Device, DeviceKind, DriverError, DriverResult};
use driver_net::{
    MacAddress, NetBuf, NetBufBox, NetBufHandle, NetBufPool, NetDevice, NetRxScheduler,
};
use driver_os_api::{DevIrq, IrqEvent, IrqOp, IrqResource};
use kspin::{SpinNoIrq, SpinNoPreempt};
use virtio_drivers::transport::DeviceStatus;

use crate::{
    as_driver_error,
    ops::{IrqMode, QueueSpec, VirtioDeviceOps, VirtqueueOps},
};

const NET_BUF_LEN: usize = 1526;

/// Queue indexes (spec §5.1.2: receiveq=1st, transmitq=2nd).
const QUEUE_RECEIVE: u16 = 0;
const QUEUE_TRANSMIT: u16 = 1;

/// Feature set negotiated (virtio 1.x spec §5.2.2).
const NET_F_MAC: u64 = 1 << 5;
const NET_F_STATUS: u64 = 1 << 16;
const SUPPORTED_FEATURES: u64 = NET_F_MAC
    | NET_F_STATUS
    | crate::features::RING_F_INDIRECT_DESC
    | crate::features::RING_F_EVENT_IDX
    | crate::features::F_VERSION_1
    | crate::features::F_ACCESS_PLATFORM;
// Compile-time pin: bits 5,16,28,29,32,33 as the raw-shift form carried.
const _: () = assert!(SUPPORTED_FEATURES == 0x3_3001_0020);

// virtio_net_hdr sizes (spec §5.1.6.5.5 modern=12 bytes incl. hdr_len,
// legacy=10). The in-tree header is written as zeros (no offload requested);
// only its length matters to the buffer layout.
const HDR_SIZE_MODERN: usize = 12;
const HDR_SIZE_LEGACY: usize = 10;

// Config space (spec §5.2.2): mac@0 (6 bytes), status@8, ...
const CFG_MAC: usize = 0;

/// Device state guarded by one SpinNoIrq (the lock the shim callback never
/// takes and task context acquires before `bufs`).
struct DeviceState<D: VirtioDeviceOps> {
    rx: Option<D::Queue>,
    tx: Option<D::Queue>,
    /// None transiently while a failure lane tears the queues down
    /// (r7b); present on every live path.
    ops: Option<D>,
    /// Legacy (10-byte) header layout: neither VERSION_1 nor MRG_RXBUF was
    /// negotiated (vendor dev_raw.rs:76-77 parity).
    legacy_header: bool,
}

impl<D: VirtioDeviceOps> DeviceState<D> {
    /// The ops handle is present on every live path; failure lanes take
    /// it out to run del_vqs without holding the state lock (r7b).
    fn ops_mut(&mut self) -> &mut D {
        self.ops.as_mut().expect("device ops live until teardown")
    }
}

/// Move both established queues out of the state for teardown.
/// Post-DRIVER_OK prefill failure teardown (r13, xreview Lb353f022f): the
/// device is live and some rx chains are published, so the close lane's
/// three steps apply — acknowledged reset (device relinquishes), discard
/// sweep of every published rx slot, then del_vqs. Skipping the sweep
/// would drop the queue with a non-empty pending table (lost-owner
/// retention = leaked vring + sentinel warn).
fn teardown_after_prefill<D: VirtioDeviceOps, const QS: usize>(
    state: &mut DeviceState<D>,
    rx_buffers: &mut [Option<NetBufBox>; QS],
) {
    state.ops_mut().set_status(DeviceStatus::empty());
    while state.ops_mut().status() != DeviceStatus::empty() {
        core::hint::spin_loop();
    }
    if let Some(rx) = state.rx.as_mut() {
        for (slot, place) in rx_buffers.iter_mut().enumerate() {
            if let Some(rx_buf) = place.as_mut() {
                let frame: &mut [u8] = rx_buf.buffer_mut();
                let mut outs: [&mut [u8]; 1] = [frame];
                let empty_in: [&[u8]; 0] = [];
                // SAFETY: the acknowledged reset stopped device access and
                // the frame is the exact segment published at prefill slot
                // `slot` (pool-slot-as-token).
                let _ = unsafe { rx.discard_chain(slot, &empty_in, &mut outs) };
            }
        }
    }
    let queues = take_queues(state);
    state.ops_mut().del_vqs(queues);
}

/// Prefill RX and stage TX pools (r7b split from try_new for the queue
/// teardown on any staging failure).
fn stage_tx<D: VirtioDeviceOps, const QS: usize>(
    _state: &mut DeviceState<D>,
    buf_pool: &Arc<NetBufPool>,
    free_tx_bufs: &mut alloc::vec::Vec<NetBufBox>,
    hdr_size: usize,
) -> DriverResult {
    for _ in 0..QS {
        let mut tx_buf = buf_pool.alloc_boxed().ok_or(DriverError::NoMemory)?;
        // Zero the in-buffer header (no offload requested).
        tx_buf.buffer_mut()[..hdr_size].fill(0);
        tx_buf.set_hdr_len(hdr_size)?;
        free_tx_bufs.push(tx_buf);
    }
    Ok(())
}

fn take_queues<D: VirtioDeviceOps>(state: &mut DeviceState<D>) -> alloc::vec::Vec<D::Queue> {
    let mut queues = alloc::vec::Vec::new();
    if let Some(rx) = state.rx.take() {
        queues.push(rx);
    }
    if let Some(tx) = state.tx.take() {
        queues.push(tx);
    }
    queues
}

/// Stage every receive slot: submit one pool buffer per slot (caller_token
/// = slot index) and kick the device once.
fn prefill_rx<D: VirtioDeviceOps, const QS: usize>(
    state: &mut DeviceState<D>,
    buf_pool: &Arc<NetBufPool>,
    rx_buffers: &mut [Option<NetBufBox>; QS],
) -> DriverResult {
    let rx_queue = state.rx.as_mut().expect("just established");
    for (i, rx_buf_place) in rx_buffers.iter_mut().enumerate() {
        let mut rx_buf = buf_pool.alloc_boxed().ok_or(DriverError::NoMemory)?;
        let mut frame: [&mut [u8]; 1] = [rx_buf.buffer_mut()];
        // SAFETY: the pool buffer is exclusively owned here and stored
        // into rx_buffers[i] immediately after, keeping it alive while the
        // device owns the descriptor (pool-slot contract, mirrors the
        // vendor receive_begin contract).
        unsafe { rx_queue.add_chain(&[], &mut frame, i) }.map_err(as_driver_error)?;
        *rx_buf_place = Some(rx_buf);
    }
    rx_queue.notify();
    Ok(())
}

/// Buffer bookkeeping for in-flight and free network buffers.
///
/// Slot indexes in these arrays ARE the seam caller_tokens: the rx pool and
/// the tx table each map a slot to one chain (c4 ruling — pool slot as
/// token, same monotonic-reuse shape pinned by the c3b slot-generation
/// guards).
struct NetBufState<const QS: usize> {
    rx_buffers: [Option<NetBufBox>; QS],
    tx_buffers: [Option<NetBufBox>; QS],
    free_tx_bufs: Vec<NetBufBox>,
}

// SAFETY: VirtIoNetDev's device state (queues + ops) is protected by
// SpinNoIrq and its buffer bookkeeping by SpinNoPreempt. Both locks provide
// the mutual exclusion required to transfer across threads and share
// immutable references; the uniform device->bufs nesting order is upheld in
// every path (see module docs).
unsafe impl<D: VirtioDeviceOps, const QS: usize> Send for VirtIoNetDev<D, QS> {}
// SAFETY: shared access is serialized by the locks described above under a
// single lock order, so immutable references may cross threads safely.
unsafe impl<D: VirtioDeviceOps, const QS: usize> Sync for VirtIoNetDev<D, QS> {}

/// The VirtIO network device driver.
///
/// Implements [`NetDevice`] with packet-level send/receive over the seam:
/// buffer pool management in-tree, interrupt scheduling through the shell's
/// shim, polling fallback when no IRQ resource was provided.
///
/// `QS` is the VirtIO queue size (the historical driver-fixed depth; the
/// device ceiling is pre-checked against it, see try_new step 1).
pub struct VirtIoNetDev<D: VirtioDeviceOps, const QS: usize> {
    bufs: SpinNoPreempt<NetBufState<QS>>,
    // Kept alive so that `NetBufBox`es in `bufs` remain valid.
    #[expect(
        dead_code,
        reason = "CG-024-lint-exceptions: dead_code: Own the RX buffer pool for the lifetime of \
                  the network device even when no direct field read is needed"
    )]
    buf_pool: Arc<NetBufPool>,
    device: Arc<SpinNoIrq<DeviceState<D>>>,
    mac: MacAddress,
    irq: Option<usize>,
    /// The shell owns the queue interrupt (registered at find_vqs); this
    /// guard only ever holds the MSI-X CONFIG vector (PCI).
    config_irq_guard: Option<DevIrq>,
    rx_scheduler: Arc<SpinNoIrq<Option<Arc<dyn NetRxScheduler>>>>,
}

impl<D: VirtioDeviceOps, const QS: usize> Drop for VirtIoNetDev<D, QS> {
    fn drop(&mut self) {
        // c4 close order (design §c4, pending final A/B/C drop-path
        // ruling): reset with spin-loop acknowledgement first — after the
        // device acknowledges reset it cannot write buffer memory — then
        // retire the config vector (its DevIrq Drop drains in-flight
        // callbacks, releasing the last Arc clone), then move the queues
        // out through `Arc::get_mut` (uniqueness guaranteed by the drain)
        // and del_vqs in task context (host contract of Device removal).
        drop(self.config_irq_guard.take());
        let Some(device) = Arc::get_mut(&mut self.device) else {
            // A callback still holds the device: the removal contract was
            // broken upstream; leaking the rings is the safe fallback
            // (same lost-owner semantics as the queue Drop guard).
            return;
        };
        let state = device.get_mut();
        // Reset with acknowledgement first: afterwards the device cannot
        // write any buffer memory, making queue detach safe (c4 ruling B
        // precondition: acknowledged reset precedes every discard_chain).
        state.ops_mut().set_status(DeviceStatus::empty());
        while state.ops_mut().status() != DeviceStatus::empty() {
            core::hint::spin_loop();
        }
        // Sweep the outstanding chains through the abandon channel
        // (family member 2) before explicit teardown: rx is legitimately
        // fully prefilled at close, so without this sweep del_vqs would
        // take the lost-owner retention path and leak the rings
        // (hardening 3's test pins the post-sweep state clean).
        let mut bufs = self.bufs.lock();
        if let Some(rx) = state.rx.as_mut() {
            for (slot, place) in bufs.rx_buffers.iter_mut().enumerate() {
                if let Some(rx_buf) = place.as_mut() {
                    let mut frame: [&mut [u8]; 1] = [rx_buf.buffer_mut()];
                    // SAFETY: acknowledged reset above; the frame is the
                    // exact buffer submitted under this slot token at
                    // prefill/recycle_rx (chain-reuse snapshot holds).
                    if unsafe { rx.discard_chain(slot, &[], &mut frame) }.unwrap_or(false) {
                        *place = None;
                    }
                }
            }
        }
        if let Some(tx) = state.tx.as_mut() {
            for (slot, place) in bufs.tx_buffers.iter_mut().enumerate() {
                if let Some(tx_buf) = place.as_mut() {
                    let frame: &[u8] = tx_buf.frame();
                    let readables: [&[u8]; 1] = [frame];
                    let mut writables: [&mut [u8]; 0] = [];
                    // SAFETY: acknowledged reset; the frame is the exact
                    // buffer submitted under this slot token at send.
                    if unsafe { tx.discard_chain(slot, &readables, &mut writables) }
                        .unwrap_or(false)
                    {
                        *place = None;
                    }
                }
            }
        }
        drop(bufs);
        let (rx, tx) = (state.rx.take(), state.tx.take());
        if let (Some(rx), Some(tx)) = (rx, tx) {
            state.ops_mut().del_vqs(alloc::vec![rx, tx]);
        }
    }
}

impl<D: VirtioDeviceOps, const QS: usize> VirtIoNetDev<D, QS> {
    /// Creates a new driver instance and initializes the device.
    ///
    /// # Arguments
    ///
    /// - `ops` - the transport-agnostic device operations (platform
    ///   shell). The shell carries the queue interrupt: when it holds an
    ///   IRQ resource, `find_vqs` registers the ISR shim through the
    ///   shell (D2: this driver never calls request_irq itself) and the
    ///   rx callback wakes the NAPI scheduler; without one, `recv()` runs
    ///   in polling mode acknowledging pending status inline (mode and
    ///   line are read back from the shell — single source of truth, c4
    ///   ruling).
    ///
    /// # Errors
    ///
    /// Returns `DriverError` on initialization failure (feature
    /// negotiation, queue establishment, buffer pool `NoMemory`,
    /// establishment interrupt failure `ResourceBusy`).
    ///
    /// # Panics
    ///
    /// Panics if establishment returns a queue count other than 2 — a
    /// broken shell contract, not a runtime condition.
    pub fn try_new(mut ops: D) -> DriverResult<Self> {
        // 1. Handshake and geometry.
        let negotiated = ops.begin_init(SUPPORTED_FEATURES);
        let legacy_header = negotiated & (1 << 32) == 0 && negotiated & (1 << 15) == 0; // !VERSION_1 && !MRG_RXBUF
        let hdr_size = if legacy_header {
            HDR_SIZE_LEGACY
        } else {
            HDR_SIZE_MODERN
        };
        // mac: spec §5.2.2 offset 0 (6 bytes).
        let mac = if negotiated & (1 << 5) != 0 {
            // SAFETY: offset 0 is Config::mac, an in-bounds 6-byte field
            // when the MAC feature is offered (spec §5.2.2, layout pinned
            // by the BlkConfig-analogous offsets documented above).
            MacAddress(unsafe { ops.read_config::<[u8; 6]>(CFG_MAC) }.map_err(as_driver_error)?)
        } else {
            MacAddress([0; 6])
        };
        // Queue-depth pre-check against the device ceiling (max_queue_size
        // consumer, c4 pre-placement landing): with a compile-time monomorphic
        // ring the driver cannot clamp QS down, so an over-declared device
        // fails fast with a clearer error than the vendor's opaque
        // InvalidParam. Delete this check if c6 re-places the method.
        let rx_ceiling = ops.max_queue_size(QUEUE_RECEIVE);
        let tx_ceiling = ops.max_queue_size(QUEUE_TRANSMIT);
        if rx_ceiling < QS as u32 || tx_ceiling < QS as u32 {
            log::warn!(
                "virtio-net: device queue size {} <{} / {} <{}> below driver QS {}",
                rx_ceiling,
                QUEUE_RECEIVE,
                tx_ceiling,
                QUEUE_TRANSMIT,
                QS
            );
            return Err(DriverError::Unsupported);
        }

        // 2. Establish both queues. rx carries the NAPI wake callback
        //    (hard-IRQ: scheduler only, no device/bufs locks — two-mechanism
        //    division: vring flag + shim ack). tx has no callback: its
        //    completions are retired by task-context recycle_tx (vendor
        //    parity: handle only scheduled RX).
        let rx_scheduler = Arc::new(SpinNoIrq::new(None));
        let has_irq = ops.interrupt_present();
        let mode = if has_irq {
            {
                let scheduler = rx_scheduler.clone();
                IrqMode::Irq(Arc::new(move || {
                    let candidate: Option<Arc<dyn NetRxScheduler>> = scheduler.lock().clone();
                    if let Some(scheduler) = candidate {
                        scheduler.schedule_rx();
                    }
                }))
            }
        } else {
            IrqMode::Polled
        };
        let mut queues = ops.find_vqs(&[
            QueueSpec {
                index: QUEUE_RECEIVE,
                depth: QS as u16,
                mode,
            },
            QueueSpec {
                index: QUEUE_TRANSMIT,
                depth: QS as u16,
                mode: IrqMode::Polled,
            },
        ])?;
        if queues.len() != 2 {
            ops.del_vqs(queues);
            return Err(DriverError::BadState);
        }
        let mut iter = queues.drain(..);
        let tx = iter.next_back().expect("length checked");
        let rx = iter.next().expect("length checked");

        // 3. Buffer pools: prefill every rx slot (caller_token = slot
        //    index — the pool-slot-as-token ruling; the c3b slot-generation
        //    guards cover this reuse pattern), then stage tx buffers with
        //    zeroed headers.
        const NONE_BUF: Option<NetBufBox> = None;
        let mut rx_buffers = [NONE_BUF; QS];
        let tx_buffers = [NONE_BUF; QS];
        let buf_pool = NetBufPool::new(2 * QS, NET_BUF_LEN)?;
        let mut free_tx_bufs = Vec::with_capacity(QS);

        let mut state = DeviceState {
            rx: Some(rx),
            tx: Some(tx),
            ops: Some(ops),
            legacy_header,
        };
        // c8/r7b (xreview L6c8df4b4c): every failure AFTER find_vqs must
        // tear the established queues down — returning Err with live
        // rings would strand them in the lost-owner retention lane.
        // TX staging is memory-only (no ring publish), safe pre-DRIVER_OK.
        if let Err(error) = stage_tx::<D, QS>(&mut state, &buf_pool, &mut free_tx_bufs, hdr_size) {
            let queues = take_queues(&mut state);
            state.ops_mut().del_vqs(queues);
            return Err(error);
        }

        // 4. The queue interrupt lives inside the shell now; the legacy
        //    global dispatch table is retired (c6 greps the symbols away).
        let irq_raw = state.ops_mut().interrupt_line();
        state.ops_mut().finish_init();

        // 5. r8 (xreview L246406765): RX prefill PUBLISHes chains and rings
        //    the doorbell — that must follow DRIVER_OK. A spec-strict
        //    device may discard notifications received before it was
        //    driven ready (and never start RX); QEMU tolerates it, which is
        //    exactly the tolerated-behavior trap we refuse elsewhere.
        if let Err(error) = prefill_rx::<D, QS>(&mut state, &buf_pool, &mut rx_buffers) {
            teardown_after_prefill::<D, QS>(&mut state, &mut rx_buffers);
            return Err(error);
        }

        Ok(Self {
            bufs: SpinNoPreempt::new(NetBufState {
                rx_buffers,
                tx_buffers,
                free_tx_bufs,
            }),
            buf_pool,
            device: Arc::new(SpinNoIrq::new(state)),
            mac,
            irq: irq_raw,
            config_irq_guard: None,
            rx_scheduler,
        })
    }

    /// Registers a dedicated MSI-X configuration IRQ during device
    /// activation (PCI only; the queue interrupt is owned by the shell).
    ///
    /// Call in sleepable task context without device locks. The installed
    /// configuration callback runs in hard-IRQ context and acquires the
    /// device's SpinNoIrq lock (ack + scheduler wake path). The callback
    /// acknowledges the config interrupt through the transport ops and
    /// wakes the rx scheduler on a config-generation change.
    ///
    /// # Errors
    /// Returns `BadState` for repeated registration or `ResourceBusy` if
    /// the provider rejects the action.
    pub fn register_config_irq(
        &mut self,
        irq: IrqResource,
        provider: &'static dyn IrqOp,
    ) -> DriverResult {
        if self.config_irq_guard.is_some() {
            return Err(DriverError::BadState);
        }
        let device = Arc::clone(&self.device);
        let scheduler = Arc::clone(&self.rx_scheduler);
        self.config_irq_guard = Some(
            DevIrq::request_with(
                provider,
                irq,
                Arc::new(move |line| {
                    let state = device.lock();
                    // Config-change ack: read the generation counter via
                    // the transport-level status path. The legacy shape
                    // asked the vendor device object; the seam shape asks
                    // the shared ops for a config generation change and
                    // wakes RX bookkeeping (mac/status updates land in
                    // knet via the next can_rx/recv poll).
                    let raw = state.ops.as_ref().map_or(0, |ops| ops.config_generation());
                    let handled = line == irq.virq().raw();
                    if handled && raw != 0 {
                        let candidate: Option<Arc<dyn NetRxScheduler>> = scheduler.lock().clone();
                        if let Some(scheduler) = candidate {
                            scheduler.schedule_rx();
                        }
                    }
                    if handled {
                        IrqEvent::HANDLED
                    } else {
                        IrqEvent::NOT_HANDLED
                    }
                }),
            )
            .map_err(|_| DriverError::ResourceBusy)?,
        );
        Ok(())
    }
}

impl<D: VirtioDeviceOps, const QS: usize> Device for VirtIoNetDev<D, QS> {
    fn name(&self) -> &str {
        "virtio-net"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Net
    }

    fn irq(&self) -> Option<usize> {
        self.irq
    }
}

impl<D: VirtioDeviceOps, const QS: usize> NetDevice for VirtIoNetDev<D, QS> {
    #[inline]
    fn mac(&self) -> MacAddress {
        self.mac
    }

    #[inline]
    fn can_tx(&self) -> bool {
        // Driver-side admission hint (vendor can_send parity): free pool
        // buffers and a free tx slot exist; the ring bound itself is
        // enforced by QueueFull on send (never bypassed).
        let bufs = self.bufs.lock();
        !bufs.free_tx_bufs.is_empty() && bufs.tx_buffers.iter().any(|slot| slot.is_none())
    }

    #[inline]
    fn can_rx(&self) -> bool {
        let mut device = self.device.lock();
        let Some(rx) = device.rx.as_mut() else {
            return false;
        };
        // Peek without consuming: any unconsumed completion means work.
        rx.peek_used().ok().flatten().is_some()
    }

    #[inline]
    fn rx_queue_len(&self) -> usize {
        QS
    }

    #[inline]
    fn tx_queue_len(&self) -> usize {
        QS
    }

    fn recycle_rx(&self, rx_buf: NetBufHandle) -> DriverResult {
        // SAFETY: `from_handle` converts a handle back to an owned NetBuf;
        // the caller guarantees validity and exclusive use.
        let mut rx_buf = unsafe { NetBuf::from_handle(rx_buf) };
        let device = &mut *self.device.lock();
        let rx = device.rx.as_mut().ok_or(DriverError::BadState)?;
        let mut bufs = self.bufs.lock();
        // Pick the free slot the buffer was retired from (recv took exactly
        // one to None); pool-slot token = index (c4 ruling).
        let Some(slot) = bufs.rx_buffers.iter().position(Option::is_none) else {
            return Err(DriverError::BadState);
        };
        let mut frame: [&mut [u8]; 1] = [rx_buf.buffer_mut()];
        // SAFETY: the buffer is exclusively owned here and stored into
        // rx_buffers[slot] immediately after, remaining alive while the
        // device owns the descriptor.
        unsafe { rx.add_chain(&[], &mut frame, slot) }.map_err(as_driver_error)?;
        rx.notify();
        bufs.rx_buffers[slot] = Some(rx_buf);
        Ok(())
    }

    fn recycle_tx(&self) -> DriverResult {
        // Uniform lock order: device first, bufs nested.
        let device = &mut *self.device.lock();
        let tx = device.tx.as_mut().ok_or(DriverError::BadState)?;
        loop {
            let Some(slot) = tx.peek_used().map_err(as_driver_error)? else {
                return Ok(());
            };
            let mut bufs = self.bufs.lock();
            let tx_buf = match bufs.tx_buffers.get_mut(slot).and_then(Option::take) {
                Some(tx_buf) => tx_buf,
                // The used head names a slot we never owned or already
                // retired: external ring input broke the pool/table
                // mapping (c8/r4, xreview L6d511f6ce/L89a5ff6e, CG-021).
                // Answer Err without touching any pool buffer — guessing
                // a release here could double-free a live frame; the
                // caller treats the reap as failed and the pool stays
                // intact for the host's error path.
                None => {
                    log::error!("virtio-net: tx used head references unowned slot {slot}");
                    return Err(DriverError::BadState);
                }
            };
            // Re-present exactly the submitted readable (the frame prefix:
            // hdr + payload — same (ptr,len) the seam snapshot recorded).
            let frame: &[u8] = tx_buf.frame();
            let readables: [&[u8]; 1] = [frame];
            let mut writables: [&mut [u8]; 0] = [];
            // SAFETY: `frame` is the buffer stored in tx_buffers[slot] at
            // send time; the device owns no write claim on it at reap.
            let completed = unsafe { tx.complete_used(slot, &readables, &mut writables) };
            bufs.free_tx_bufs.push(tx_buf);
            completed.map_err(as_driver_error)?;
        }
    }

    fn send(&self, tx_buf: NetBufHandle) -> DriverResult {
        // SAFETY: `from_handle` converts a handle back to an owned NetBuf;
        // caller guarantees validity and exclusive use.
        let tx_buf = unsafe { NetBuf::from_handle(tx_buf) };
        let device = &mut *self.device.lock();
        let tx = device.tx.as_mut().ok_or(DriverError::BadState)?;
        let mut bufs = self.bufs.lock();
        let slot = bufs
            .tx_buffers
            .iter()
            .position(Option::is_none)
            .ok_or(DriverError::NoMemory)?;
        // Publish the chain from the local buffer (readable = hdr+payload
        // frame prefix), then hand ownership to the table under the same
        // held lock order.
        let frame: &[u8] = tx_buf.frame();
        let readables: [&[u8]; 1] = [frame];
        let mut writables: [&mut [u8]; 0] = [];
        // SAFETY: the buffer's frame bytes stay live and unaliased while
        // added below; ownership moves to tx_buffers[slot] immediately
        // after, keeping it alive until this slot's chain retires
        // (recycle_tx re-presents the exact frame; the seam snapshot
        // guards any substitution).
        unsafe { tx.add_chain(&readables, &mut writables, slot) }.map_err(as_driver_error)?;
        tx.notify();
        bufs.tx_buffers[slot] = Some(tx_buf);
        Ok(())
    }

    fn recv(&self) -> DriverResult<NetBufHandle> {
        let device = &mut *self.device.lock();
        if self.irq.is_none() {
            // Task context owns ISR acknowledgment when no IRQ handler exists.
            let _ = device.ops_mut().ack_interrupt();
        }
        // For IRQ-backed devices, reading the ISR here could clear an event
        // that arrived after the handler scheduled RX.
        let rx = device.rx.as_mut().ok_or(DriverError::BadState)?;
        let slot = match rx.peek_used().map_err(as_driver_error)? {
            Some(slot) => slot,
            None => return Err(DriverError::WouldBlock),
        };
        let mut bufs = self.bufs.lock();
        let mut rx_buf = bufs
            .rx_buffers
            .get_mut(slot)
            .and_then(Option::take)
            .ok_or(DriverError::BadState)?;
        let hdr_size = if device.legacy_header {
            HDR_SIZE_LEGACY
        } else {
            HDR_SIZE_MODERN
        };
        let mut frame: [&mut [u8]; 1] = [rx_buf.buffer_mut()];
        let readables: [&[u8]; 0] = [];
        // SAFETY: the buffer from rx_buffers[slot] is exactly the one
        // submitted under this slot token at prefill or recycle_rx (the
        // chain-reuse invariant enforced by the seam rejects any drift).
        let reaped = unsafe { rx.complete_used(slot, &readables, &mut frame) };
        let written = match reaped {
            Ok(written) => written,
            Err(e) => {
                // Put the buffer back so the pool is not corrupted on a
                // device-contract error path.
                bufs.rx_buffers[slot] = Some(rx_buf);
                return Err(as_driver_error(e));
            }
        };
        // Packet length = device-written bytes minus the in-buffer header
        // (vendor receive_complete arithmetic: used.len covers hdr+payload).
        let packet_len = usize::try_from(written)
            .ok()
            .and_then(|written| written.checked_sub(hdr_size))
            .ok_or(DriverError::Io)?;
        rx_buf.set_payload_len(packet_len)?;
        rx_buf.set_hdr_len(hdr_size)?;
        Ok(rx_buf.into_handle())
    }

    fn alloc_tx_buf(&self, size: usize) -> DriverResult<NetBufHandle> {
        let mut net_buf = self
            .bufs
            .lock()
            .free_tx_bufs
            .pop()
            .ok_or(DriverError::NoMemory)?;
        net_buf.set_payload_len(size)?;
        Ok(net_buf.into_handle())
    }

    fn set_rx_scheduler(&self, scheduler: Option<Arc<dyn NetRxScheduler>>) -> DriverResult {
        if scheduler.is_some() && self.irq.is_none() {
            return Err(DriverError::Unsupported);
        }
        *self.rx_scheduler.lock() = scheduler;
        Ok(())
    }
}

unittest::path_mod_test!(net_unittest, "../ut-tests/net_unittest.rs");
