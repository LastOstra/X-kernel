// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! VirtIO network driver adapter.
use alloc::{collections::BTreeSet, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicUsize, Ordering};

use driver_base::{Device, DeviceKind, DriverError, DriverResult};
use driver_net::{
    MacAddress, NetBuf, NetBufBox, NetBufHandle, NetBufPool, NetDevice, NetRxScheduler,
};
use driver_os_api::{DevIrq, IrqEvent, IrqOp, IrqResource};
use kspin::{SpinNoIrq, SpinNoPreempt, static_lock};
use virtio_drivers::{
    DmaBackend, Hal, StaticHal, device::net::VirtIONetRaw as InnerDev, transport::Transport,
};

use crate::as_driver_error;

const NET_BUF_LEN: usize = 1526;

static NEXT_IRQ_HANDLE_ID: AtomicUsize = AtomicUsize::new(0);

trait VirtIoNetIrqAck: Send + Sync {
    fn ack_interrupt(&self) -> bool;
    fn handle_id(&self) -> usize;
    fn irq(&self) -> usize;
    fn schedule_rx(&self);
}

struct VirtIoNetIrqHandle<
    H: Hal,
    T: Transport,
    const QS: usize,
    B: DmaBackend + Send = StaticHal<H>,
> {
    inner: Arc<SpinNoIrq<InnerDev<H, T, QS, B>>>,
    rx_scheduler: Arc<SpinNoIrq<Option<Arc<dyn NetRxScheduler>>>>,
    id: usize,
    irq: usize,
}

// SAFETY: VirtIoNetIrqHandle only accesses the device through SpinNoIrq,
// which provides mutual exclusion. The inner InnerDev is safe to share
// across threads when protected by a lock.
unsafe impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> Send
    for VirtIoNetIrqHandle<H, T, QS, B>
{
}
// SAFETY: VirtIoNetIrqHandle only accesses the device through SpinNoIrq,
// which provides mutual exclusion for shared references as well.
unsafe impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> Sync
    for VirtIoNetIrqHandle<H, T, QS, B>
{
}

impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> VirtIoNetIrqAck
    for VirtIoNetIrqHandle<H, T, QS, B>
{
    fn ack_interrupt(&self) -> bool {
        self.inner.lock().handle_interrupt()
    }

    fn handle_id(&self) -> usize {
        self.id
    }

    fn irq(&self) -> usize {
        self.irq
    }

    fn schedule_rx(&self) {
        let scheduler = self.rx_scheduler.lock().clone();
        if let Some(scheduler) = scheduler {
            scheduler.schedule_rx();
        }
    }
}

impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> VirtIoNetIrqHandle<H, T, QS, B> {
    /// Runs in hard IRQ context without a current process and must not sleep.
    /// Acquires the device's `SpinNoIrq`; callers must not already hold it.
    fn handle_config_interrupt(&self) -> bool {
        self.inner.lock().handle_config_interrupt().unwrap_or(false)
    }
}

static_lock! {
    static NET_IRQ_HANDLES: SpinNoIrq<Vec<Arc<dyn VirtIoNetIrqAck>>> = SpinNoIrq::new(Vec::new());
}
static_lock! {
    static REGISTERED_NET_IRQS: SpinNoIrq<BTreeSet<usize>> = SpinNoIrq::new(BTreeSet::new());
}
static_lock! {
    /// Keeps the network interrupt registrations alive for the lifetime of the
    /// kernel; dropping a [`DevIrq`] guard would release the handler.
    static NET_IRQ_GUARDS: SpinNoIrq<Vec<DevIrq>> = SpinNoIrq::new(Vec::new());
}

fn remove_virtio_net_irq_handle(handle_id: usize) {
    NET_IRQ_HANDLES
        .lock()
        .retain(|handle| handle.handle_id() != handle_id);
}

fn handle_virtio_net_irq(irq: usize) -> IrqEvent {
    let handles = NET_IRQ_HANDLES.lock();
    let mut is_handled = false;
    for irq_handle in handles.iter() {
        if irq_handle.irq() != irq {
            continue;
        }
        if irq_handle.ack_interrupt() {
            irq_handle.schedule_rx();
            is_handled = true;
        }
    }
    if is_handled {
        IrqEvent::HANDLED
    } else {
        IrqEvent::NOT_HANDLED
    }
}

fn register_virtio_net_irq<
    H: Hal + 'static,
    T: Transport + 'static,
    const QS: usize,
    B: DmaBackend + Send + 'static,
>(
    irq_provider: &'static dyn IrqOp,
    irq: IrqResource,
    inner: &Arc<SpinNoIrq<InnerDev<H, T, QS, B>>>,
    rx_scheduler: &Arc<SpinNoIrq<Option<Arc<dyn NetRxScheduler>>>>,
) -> DriverResult<usize> {
    let raw_irq = irq.virq().raw();
    let handle_id = NEXT_IRQ_HANDLE_ID.fetch_add(1, Ordering::Relaxed);
    NET_IRQ_HANDLES
        .lock()
        .push(Arc::new(VirtIoNetIrqHandle::<H, T, QS, B> {
            inner: inner.clone(),
            rx_scheduler: rx_scheduler.clone(),
            id: handle_id,
            irq: raw_irq,
        }));

    if REGISTERED_NET_IRQS.lock().insert(raw_irq) {
        match DevIrq::request_with(irq_provider, irq, Arc::new(handle_virtio_net_irq)) {
            Ok(guard) => NET_IRQ_GUARDS.lock().push(guard),
            Err(_) => {
                remove_virtio_net_irq_handle(handle_id);
                REGISTERED_NET_IRQS.lock().remove(&raw_irq);
                return Err(DriverError::ResourceBusy);
            }
        }
    }

    Ok(handle_id)
}

fn unregister_virtio_net_irq(irq: usize, handle_id: usize) {
    remove_virtio_net_irq_handle(handle_id);

    let irq_still_used = NET_IRQ_HANDLES.lock().iter().any(|h| h.irq() == irq);
    if !irq_still_used {
        REGISTERED_NET_IRQS.lock().remove(&irq);
        let guard = {
            let mut guards = NET_IRQ_GUARDS.lock();
            guards
                .iter()
                .position(|guard| guard.virq().raw() == irq)
                .map(|index| guards.swap_remove(index))
        };
        drop(guard);
    }
}

/// The VirtIO network device driver.
///
/// Wraps `VirtIONetRaw` from `virtio-drivers` and implements the
/// [`NetDevice`] trait, providing packet-level send/receive with buffer
/// pool management, interrupt-driven IRQ acknowledgment, and a polling
/// fallback when no IRQ is registered.
///
/// `QS` is the VirtIO queue size.
///
/// # Type Parameters
///
/// - `H` - VirtIO HAL implementation for DMA allocation.
/// - `T` - Transport layer (MMIO or PCI).
/// - `QS` - VirtIO queue size (number of descriptors).
///
/// # Concurrency
///
/// The inner device is wrapped in `Arc<SpinNoIrq<...>>` because a configured
/// IRQ callback runs in interrupt context and must access the device
/// concurrently with normal send/receive operations.
///
/// # Example
///
/// ```ignore
/// let (kind, transport, irq) = virtio::probe_pci_device::<HalImpl, _>(...).unwrap();
/// let mut net = VirtIoNetDev::<HalImpl, _, 256>::try_new(transport, Some(irq), Some(irq_provider))?;
/// let tx_buf = net.alloc_tx_buf(1500)?;
/// // ... fill tx_buf and send ...
/// net.send(tx_buf)?;
/// let rx_buf = net.recv()?;
/// ```
pub struct VirtIoNetDev<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send = StaticHal<H>>
{
    bufs: SpinNoPreempt<NetBufState<QS>>,
    // Kept alive so that `NetBufBox`es in `bufs` remain valid.
    buf_pool: Arc<NetBufPool>,
    inner: Arc<SpinNoIrq<InnerDev<H, T, QS, B>>>,
    mac: MacAddress,
    irq: Option<usize>,
    irq_handle_id: Option<usize>,
    config_irq_guard: Option<DevIrq>,
    rx_scheduler: Arc<SpinNoIrq<Option<Arc<dyn NetRxScheduler>>>>,
}

/// Buffer bookkeeping for in-flight and free network buffers.
///
/// This state is only touched from task context, so it is guarded by a
/// `SpinNoPreempt` lock. A configured IRQ handler only acks the device via
/// `inner` and never touches these buffers, so the two locks never deadlock.
struct NetBufState<const QS: usize> {
    rx_buffers: [Option<NetBufBox>; QS],
    tx_buffers: [Option<NetBufBox>; QS],
    free_tx_bufs: Vec<NetBufBox>,
}

// SAFETY: VirtIoNetDev's device state (InnerDev) is protected by SpinNoIrq and
// its buffer bookkeeping by SpinNoPreempt. Both locks provide the mutual
// exclusion required to transfer across threads and share immutable references.
unsafe impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> Send
    for VirtIoNetDev<H, T, QS, B>
{
}
// SAFETY: VirtIoNetDev's device state (InnerDev) is protected by SpinNoIrq and
// its buffer bookkeeping by SpinNoPreempt, so shared references remain synchronized.
unsafe impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> Sync
    for VirtIoNetDev<H, T, QS, B>
{
}

impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> Drop
    for VirtIoNetDev<H, T, QS, B>
{
    fn drop(&mut self) {
        {
            let mut inner = self.inner.lock();
            inner.shutdown();
            let buffers = self.bufs.get_mut();
            for (token, rx) in buffers.rx_buffers.iter_mut().enumerate() {
                if let Some(rx) = rx {
                    // SAFETY: reset stopped device access; each slot owns its posted buffer.
                    unsafe { inner.detach_receive(token as u16, rx.buffer_mut()) };
                }
            }
            for (token, tx) in buffers.tx_buffers.iter().enumerate() {
                if let Some(tx) = tx {
                    // SAFETY: the slot retains the submitted frame through queue reset.
                    unsafe { inner.detach_transmit(token as u16, tx.frame()) };
                }
            }
        }
        drop(self.config_irq_guard.take());
        if let (Some(irq), Some(handle_id)) = (self.irq, self.irq_handle_id) {
            unregister_virtio_net_irq(irq, handle_id);
        }
    }
}

impl<H: Hal + 'static, T: Transport + 'static, const QS: usize, B: DmaBackend + Send + 'static>
    VirtIoNetDev<H, T, QS, B>
{
    /// Registers a dedicated MSI-X configuration IRQ during device activation.
    ///
    /// Call in sleepable task context without device locks. The callback runs
    /// in hard IRQ context under the same device lock as queue access. Drop
    /// detaches and drains this action before releasing the transport.
    ///
    /// # Errors
    /// Returns `BadState` for repeated registration or `ResourceBusy` if the
    /// provider rejects the action. Supply the transport's configuration IRQ.
    pub fn register_config_irq(
        &mut self,
        irq: IrqResource,
        provider: &'static dyn IrqOp,
    ) -> DriverResult {
        if self.config_irq_guard.is_some() {
            return Err(DriverError::BadState);
        }
        let handle = Arc::new(VirtIoNetIrqHandle {
            inner: self.inner.clone(),
            rx_scheduler: self.rx_scheduler.clone(),
            id: 0,
            irq: irq.virq().raw(),
        });
        self.config_irq_guard = Some(
            DevIrq::request_with(
                provider,
                irq,
                Arc::new(move |line| {
                    if line == handle.irq() && handle.handle_config_interrupt() {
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

    /// Builds both queues using the device's prepared DMA backend in task context.
    /// A failed probe resets the device before releasing posted buffers.
    pub fn try_new_with_dma(
        transport: T,
        irq: Option<IrqResource>,
        irq_provider: Option<&'static dyn IrqOp>,
        backend: B,
    ) -> DriverResult<Self> {
        const NONE_BUF: Option<NetBufBox> = None;
        let buf_pool = NetBufPool::new(2 * QS, NET_BUF_LEN)?;
        let inner = InnerDev::new_with_dma(transport, backend).map_err(as_driver_error)?;
        let mut device = Self {
            bufs: SpinNoPreempt::new(NetBufState {
                rx_buffers: [NONE_BUF; QS],
                tx_buffers: [NONE_BUF; QS],
                free_tx_bufs: Vec::with_capacity(QS),
            }),
            mac: MacAddress(inner.mac_address()),
            inner: Arc::new(SpinNoIrq::new(inner)),
            buf_pool,
            irq: irq.map(|resource| resource.virq().raw()),
            irq_handle_id: None,
            config_irq_guard: None,
            rx_scheduler: Arc::new(SpinNoIrq::new(None)),
        };

        let buffers = device.bufs.get_mut();
        for _ in 0..QS {
            let mut tx = device.buf_pool.alloc_boxed().ok_or(DriverError::NoMemory)?;
            let header = device
                .inner
                .lock()
                .fill_buffer_header(tx.buffer_mut())
                .map_err(as_driver_error)?;
            tx.set_hdr_len(header)?;
            buffers.free_tx_bufs.push(tx);
        }
        for (token, slot) in buffers.rx_buffers.iter_mut().enumerate() {
            let mut rx = device.buf_pool.alloc_boxed().ok_or(DriverError::NoMemory)?;
            // SAFETY: rx owns initialized, exclusive storage and moves into the
            // posted slot on success. The slot stays live until receive_complete
            // releases its mapping, or reset stops device access and Drop calls
            // detach_receive before releasing the buffer, including probe failure.
            let posted = unsafe { device.inner.lock().receive_begin(rx.buffer_mut()) }
                .map_err(as_driver_error)?;
            assert_eq!(usize::from(posted), token);
            *slot = Some(rx);
        }
        if let Some(resource) = irq {
            device.irq_handle_id = Some(register_virtio_net_irq(
                irq_provider.ok_or(DriverError::InvalidInput)?,
                resource,
                &device.inner,
                &device.rx_scheduler,
            )?);
        }
        Ok(device)
    }
}

impl<H: Hal + 'static, T: Transport + 'static, const QS: usize> VirtIoNetDev<H, T, QS> {
    /// Creates a new driver instance and initializes the device, or returns
    /// an error if any step fails.
    ///
    /// # Arguments
    ///
    /// - `transport` - The VirtIO transport (MMIO or PCI) for this device.
    /// - `irq` - Optional mapped IRQ resource. If provided, an interrupt
    ///   handler is registered to acknowledge device interrupts. If omitted,
    ///   `recv()` acknowledges pending interrupts while polling the receive
    ///   queue.
    ///
    /// # Errors
    ///
    /// Returns `DriverError` if:
    /// - Device initialization fails (feature negotiation, queue setup).
    /// - Buffer pool allocation fails (`NoMemory`).
    /// - IRQ registration fails (`ResourceBusy`).
    ///
    /// # Panics
    ///
    /// Panics if `receive_begin` returns a token that does not match the
    /// expected sequential index (asserts internal consistency).
    pub fn try_new(
        transport: T,
        irq: Option<IrqResource>,
        irq_provider: Option<&'static dyn IrqOp>,
    ) -> DriverResult<Self> {
        Self::try_new_with_dma(transport, irq, irq_provider, StaticHal::default())
    }
}

impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> Device
    for VirtIoNetDev<H, T, QS, B>
{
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

impl<H: Hal, T: Transport, const QS: usize, B: DmaBackend + Send> NetDevice
    for VirtIoNetDev<H, T, QS, B>
{
    #[inline]
    fn mac(&self) -> MacAddress {
        self.mac
    }

    #[inline]
    fn can_tx(&self) -> bool {
        let has_free = !self.bufs.lock().free_tx_bufs.is_empty();
        has_free && self.inner.lock().can_send()
    }

    #[inline]
    fn can_rx(&self) -> bool {
        self.inner.lock().poll_receive().is_some()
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
        // SAFETY: `from_handle` converts a handle back to an owned `NetBuf`.
        // The caller guarantees the handle is valid and not used elsewhere.
        let mut rx_buf = unsafe { NetBuf::from_handle(rx_buf) };
        let mut bufs = self.bufs.lock();
        // SAFETY: `receive_begin` requires exclusive access to the buffer.
        // We own `rx_buf` and will store it in `rx_buffers[new_token]`
        // immediately after, ensuring it lives as long as the device holds
        // the token.
        let new_token = unsafe {
            self.inner
                .lock()
                .receive_begin(rx_buf.buffer_mut())
                .map_err(as_driver_error)?
        };
        // `rx_buffers[new_token]` is expected to be `None` since it was taken
        // away at `Self::recv()` and has not been added back.
        if bufs.rx_buffers[new_token as usize].is_some() {
            return Err(DriverError::BadState);
        }
        bufs.rx_buffers[new_token as usize] = Some(rx_buf);
        Ok(())
    }

    fn recycle_tx(&self) -> DriverResult {
        // Release both locks between tokens so concurrent packet I/O can progress.
        loop {
            let mut bufs = self.bufs.lock();
            let mut inner = self.inner.lock();
            let Some(token) = inner.poll_transmit() else {
                break;
            };
            let slot = &mut bufs.tx_buffers[token as usize];
            let tx_buf = slot.as_ref().ok_or(DriverError::BadState)?;
            // SAFETY: send stored this exact submitted frame in tx_buffers[token].
            // The buffer and device locks cover polling and completion. The slot
            // retains the frame until successful completion releases its mapping.
            unsafe {
                inner
                    .transmit_complete(token, tx_buf.frame())
                    .map_err(as_driver_error)?;
            }
            let tx_buf = slot.take().ok_or(DriverError::BadState)?;
            bufs.free_tx_bufs.push(tx_buf);
        }
        Ok(())
    }

    fn send(&self, tx_buf: NetBufHandle) -> DriverResult {
        // SAFETY: `from_handle` converts a handle back to an owned `NetBuf`.
        // The caller guarantees the handle is valid and not used elsewhere.
        let tx_buf = unsafe { NetBuf::from_handle(tx_buf) };
        let mut bufs = self.bufs.lock();
        // SAFETY: tx_buf exclusively owns the initialized frame and moves into
        // tx_buffers[token] on success. The slot retains it until recycle_tx
        // completes the mapping, or Drop resets the device and calls
        // detach_transmit before releasing the frame.
        let token = unsafe {
            self.inner
                .lock()
                .transmit_begin(tx_buf.frame())
                .map_err(as_driver_error)?
        };
        bufs.tx_buffers[token as usize] = Some(tx_buf);
        Ok(())
    }

    fn recv(&self) -> DriverResult<NetBufHandle> {
        if self.irq.is_none() {
            // Task context owns ISR acknowledgment when no IRQ handler exists.
            self.inner.lock().ack_interrupt();
        }
        // For IRQ-backed devices, reading the ISR here could clear an event
        // that arrived after the handler scheduled RX.
        let mut bufs = self.bufs.lock();
        let token = {
            let inner = self.inner.lock();
            inner.poll_receive()
        };
        if let Some(token) = token {
            let slot = &mut bufs.rx_buffers[token as usize];
            let rx_buf = slot.as_mut().ok_or(DriverError::BadState)?;
            // SAFETY: the slot retains the same buffer submitted by
            // try_new_with_dma or recycle_rx, exclusively held under bufs.
            // Completion reclaims the mapping on success or invalid-length
            // IoError, so those outcomes remove the slot below. Other errors
            // retain it for device reset and detach_receive during Drop.
            let completed = unsafe {
                self.inner
                    .lock()
                    .receive_complete(token, rx_buf.buffer_mut())
            };
            if matches!(completed, Err(virtio_drivers::Error::IoError)) {
                slot.take();
            }
            let (hdr_len, pkt_len) = completed.map_err(as_driver_error)?;
            let mut rx_buf = slot.take().ok_or(DriverError::BadState)?;
            rx_buf.set_hdr_len(hdr_len)?;
            rx_buf.set_payload_len(pkt_len)?;

            Ok(rx_buf.into_handle())
        } else {
            Err(DriverError::WouldBlock)
        }
    }

    fn alloc_tx_buf(&self, size: usize) -> DriverResult<NetBufHandle> {
        // 0. Allocate a buffer from the queue.
        let mut net_buf = self
            .bufs
            .lock()
            .free_tx_bufs
            .pop()
            .ok_or(DriverError::NoMemory)?;
        let pkt_len = size;

        net_buf.set_payload_len(pkt_len)?;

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
