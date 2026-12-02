// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! `OpsShell`: the shared monomorphized implementation of
//! [`crate::ops::VirtioDeviceOps`] over any register transport.
//!
//! One shell serves every transport (MMIO lease, PCI endpoint, and — in
//! tests — the mock), so the queue/IRQ handshake exists exactly once in the
//! tree. The shell lives in the device crate so the feature-driver unit
//! tests drive the SAME code as production (equivalence pins, design §9).
//!
//! Services are constructor inputs, respecting the type-purity gate at a
//! different layer than the trait: `VirtioDeviceOps` signatures stay
//! domain-only, while this shell's `new` takes the OS-service triple
//! `(irq, backend, provider)` that the platform shell assembled from the
//! transport capability. DMA capability instances are device-scoped, one
//! per shell (design §9 c2 note: same scope as the current glue wiring).

use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use core::{fmt::Debug, mem::ManuallyDrop};

use driver_base::{DriverError, DriverResult};
use driver_os_api::{DevIrq, IrqEvent, IrqOp, IrqResource, ResError};
use kalloc_types::KBox;
use kspin::SpinNoIrq;
use virtio_drivers::{
    BufferDirection, DmaBackend, Error, Hal, PhysAddr, Result as VirtioResult,
    queue::VirtQueue,
    transport::{DeviceStatus, DeviceType, InterruptStatus, Transport},
};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use crate::{
    as_driver_error,
    ops::{IrqMode, QueueSpec, VirtioDeviceOps, VirtqueueOps},
};

/// VIRTIO_F_VERSION_1: must be accepted when offered (spec >6.1 driver
/// requirements, mirrored from the vendor begin_init debug assertion).
const VERSION_1_BIT: u64 = 1 << 32;

/// One outstanding submission: caller token plus the per-segment
/// (ptr, len) snapshot taken at add time. The `get_used` reaper must
/// re-present the SAME buffers, segment by segment — the chain-reuse
/// invariant (c3a hard constraint): vendor `pop_used` feeds these slices
/// to unmap, and a pointer substitution would unmap memory the device
/// never wrote while leaking what it did. Recording the snapshot is what
/// lets the shell reject a mismatched reaper instead of feeding the
/// vring the wrong addresses.
struct Pending {
    queue_token: u16,
    caller_token: usize,
    readable: KBox<[(*const u8, usize)]>,
    writable: KBox<[(*const u8, usize)]>,
}

/// Queue handle over the vring façade, sharing the shell's transport core.
///
/// The ring depth is a run-time property of the [`VirtQueue`] (established by
/// `find_vqs` from the requested `QueueSpec::depth` intersected with the device
/// advertisement), so the handle carries no `SIZE` type parameter — one
/// monomorph per transport/HAL/DMA-backend triple, like Linux's single
/// `virtqueue`.
pub struct OpsQueue<V, H, B>
where
    V: Transport + Send + 'static,
    H: Hal,
    B: DmaBackend,
{
    inner: ManuallyDrop<VirtQueue<H, B>>,
    idx: u16,
    shim_slot: usize,
    core: Arc<SpinNoIrq<V>>,
    pending: VecDeque<Pending>,
    /// Caller token of an unconsumed `peek_used` (two-step reclaim state,
    /// c3b ruling): `complete_used` only accepts this exact token.
    peeked: Option<usize>,
}

/// How the shell's ISR shim decides to dispatch (c8/r3, architect ruling:
/// construction-time topology parameter — the assembler knows the interrupt
/// form; the shell must not reverse-query hardware, and the seam trait grows
/// no method for it).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptDelivery {
    /// INTx / shared-line form: acknowledge through the device ISR register
    /// and fan out on QUEUE_INTERRUPT (vendor-equivalent, Linux
    /// vring_interrupt shape for shared lines).
    SharedIsrFanout,
    /// MSI-X single-vector form: the vector fires with queue meaning and the
    /// shared ISR register is invalid (virtio 1.x §2.1.2) — dispatch the
    /// registered queue callbacks directly without reading it. Per-queue
    /// multi-vector delivery belongs to the M4 PCI design.
    DirectScan,
}

/// c7-r1 test seam (xreview L4e69758): forces the next pending-snapshot
/// allocation to fail through the real DmaError channel, pinning that no
/// vring chain is published when the fallible snapshots precede `add`.
#[cfg(unittest)]
pub(crate) static TEST_FAIL_NEXT_SNAPSHOT_ALLOC: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(0);

/// Builds one chain snapshot with NOWAIT allocation only — no intermediate
/// Vec (r8, xreview L060319d99: collect::<Vec> kept a default-allocator
/// allocation on the sleep-forbidden lane).
fn snapshot_nowait<I: ExactSizeIterator<Item = (*const u8, usize)>>(
    segs: I,
) -> VirtioResult<KBox<[(*const u8, usize)]>> {
    let mut storage =
        KBox::new_uninit_slice_with_flags(segs.len(), kalloc_types::AllocFlags::NOWAIT)
            .map_err(|_| Error::DmaError)?;
    for (slot, value) in storage.iter_mut().zip(segs) {
        slot.write(value);
    }
    // SAFETY: every slot was written above (zip over an ExactSizeIterator
    // of exactly `len` pairs); the source buffers were only dereferenced
    // for ptr/len values, never owned here.
    Ok(unsafe { storage.assume_init() })
}

// The pending table carries raw pointers under the caller buffer-lifetime
// contract (the same story RngRequest's ManuallyDrop documents): entries only
// reference memory the caller guarantees alive until get_used returns the
// token or del_vqs tears the queue down.
// SAFETY: mirrors the vendor `unsafe impl Send for VirtQueue` (queue.rs:844)
// plus the caller contract above; no shared mutability escapes the handle.
unsafe impl<V, H, B> Send for OpsQueue<V, H, B>
where
    V: Transport + Send + 'static,
    H: Hal,
    B: DmaBackend,
{
}

impl<V, H, B> Drop for OpsQueue<V, H, B>
where
    V: Transport + Send + 'static,
    H: Hal,
    B: DmaBackend,
{
    fn drop(&mut self) {
        // Lost-owner retention (equivalence with the retired black box's
        // ManuallyDrop): while submissions are outstanding the device may
        // still write the caller's buffers, so the queue stays published
        // and its DMA backing is deliberately retained instead of freed
        // under the device. Only a fully reaped queue tears itself down
        // (unset first, then release, matching the old device-handle drop).
        if self.pending.is_empty() {
            self.core.lock().queue_unset(self.idx);
            // SAFETY: this is the single drop site; the pending-empty guard
            // means no used entry can reference the freed ring afterwards.
            unsafe { ManuallyDrop::drop(&mut self.inner) };
        }
    }
}

impl<V, H, B> VirtqueueOps for OpsQueue<V, H, B>
where
    V: Transport + Send + 'static,
    H: Hal + 'static,
    B: DmaBackend + Clone + 'static,
{
    fn index(&self) -> u16 {
        self.idx
    }

    fn queue_depth(&self) -> u16 {
        self.inner.num()
    }

    fn notify(&mut self) {
        if self.inner.should_notify() {
            self.core.lock().notify(self.idx);
        }
    }

    fn arm_interrupt(&mut self) {
        self.inner.set_dev_notify(true);
    }

    fn mask_interrupt(&mut self) {
        self.inner.set_dev_notify(false);
    }

    fn has_used(&mut self) -> bool {
        // "The device reports used buffers" == a used-ring entry is ready to
        // pop, which is the vendor's `can_pop()` (`last_used_idx != used->idx`,
        // queue.rs:686). This mirrors Linux `virtqueue_enable_cb`, whose return
        // `virtblk_done` loops on. NOT `!is_empty()`: `num_used` counts
        // descriptors still *owned by the device* (submitted, awaiting recycle),
        // so it is non-zero for a freshly dispatched chain that has not completed
        // -- using it here would report "used available" for every in-flight
        // request and spin the completion drain forever.
        self.inner.can_pop()
    }

    unsafe fn add_chain<'r: 'w, 'w>(
        &mut self,
        readable: &[&'r [u8]],
        writable: &mut [&'w mut [u8]],
        token: usize,
    ) -> VirtioResult<bool> {
        // Empty-chain rejection (design §2 v3 invariant): no descriptors,
        // no vring meaning. The chain-order invariant (readables head,
        // writables tail, blk status last) is the caller's contract;
        // vendor add() maps them in the given order.
        if readable.is_empty() && writable.is_empty() {
            return Err(Error::InvalidParam);
        }
        // Snapshot first, publish second: the fallible switch (std Box
        // abort → KBox Err) split the OOM-era atomicity into two steps —
        // wherever a failure face opens, the ordering must close before
        // that failure point. Building the snapshots after `add` would
        // answer Err with a live vring chain that no table tracks
        // (unreclaimable, invisible to discard sweeps).
        #[cfg(unittest)]
        if TEST_FAIL_NEXT_SNAPSHOT_ALLOC.swap(0, core::sync::atomic::Ordering::Relaxed) > 0 {
            return Err(Error::DmaError);
        }
        // r7a/F3 (xreview Lc9e5ca304): callers reach add_chain under their
        // state SpinNoIrq (blk queue_rq, net xmit), so the snapshots must
        // never sleep — NOWAIT, per the c2 ruling "no alloc/free or
        // possibly-sleeping call inside the lease critical section".
        // NOWAIT failure answers Err BEFORE publication, and r1's
        // snapshot-first ordering closes that Err lane with the chain
        // untouched (r1×r7 co-lock: each knife alone looks incomplete).
        let snap_readable = snapshot_nowait(readable.iter().map(|b| (b.as_ptr(), b.len())))?;
        let snap_writable = snapshot_nowait(writable.iter().map(|b| (b.as_ptr(), b.len())))?;
        // SAFETY: the VirtqueueOps contract keeps every segment live and
        // unaliased until get_used returns this token with the same
        // layout (recorded below) or del_vqs tears the queue down.
        let queue_token = unsafe { self.inner.add(readable, writable) }?;
        self.pending.push_back(Pending {
            queue_token,
            caller_token: token,
            readable: snap_readable,
            writable: snap_writable,
        });
        Ok(true)
    }

    unsafe fn add_write(
        &mut self,
        readable: &[u8],
        writable: &mut [u8],
        token: usize,
    ) -> VirtioResult<bool> {
        // The 1+1 shape stays a two-segment chain (rng, blk status pairs).
        let mut outputs: [&mut [u8]; 1] = [writable];
        if readable.is_empty() {
            // SAFETY: single writable segment, caller-reclaimed per the
            // add_chain contract.
            unsafe { self.add_chain(&[], &mut outputs, token) }
        } else {
            let readables: [&[u8]; 1] = [readable];
            // SAFETY: 1+1 chain, caller re-presents the buffer at get_used.
            unsafe { self.add_chain(&readables, &mut outputs, token) }
        }
    }

    unsafe fn add_read(&mut self, buffer: &[u8], token: usize) -> VirtioResult<bool> {
        let inputs: [&[u8]; 1] = [buffer];
        let mut outputs: [&mut [u8]; 0] = [];
        // SAFETY: single readable segment, caller-retained until reap.
        unsafe { self.add_chain(&inputs, &mut outputs, token) }
    }

    fn peek_used(&mut self) -> VirtioResult<Option<usize>> {
        // The used head references a chain by descriptor id; find the
        // matching outstanding entry (bounded by the run-time ring depth).
        // Out-of-order
        // device completions resolve here: the ring is in completion
        // order, the entry lookup maps it back to its submission
        // (vendor shape: queue.rs:624 peek_used yields the head id only).
        let Some(head) = self.inner.peek_used() else {
            self.peeked = None;
            return Ok(None);
        };
        let Some(entry) = self.pending.iter().find(|p| p.queue_token == head) else {
            // Unattributable used entry: contract violation, surfaced as
            // the vendor's WrongToken equivalent (trait doc above).
            return Err(Error::WrongToken);
        };
        self.peeked = Some(entry.caller_token);
        Ok(Some(entry.caller_token))
    }

    unsafe fn complete_used<'r: 'w, 'w>(
        &mut self,
        caller_token: usize,
        readable: &[&'r [u8]],
        writable: &mut [&'w mut [u8]],
    ) -> VirtioResult<u32> {
        // Hard requirement 1: complete what you peeked (c3b ruling).
        if self.peeked != Some(caller_token) {
            return Err(Error::NotReady);
        }
        let pos = self
            .pending
            .iter()
            .position(|p| p.caller_token == caller_token)
            .ok_or(Error::WrongToken)?;
        // Hard requirement 2: head first — the entry must still be the
        // used-ring head (a device-advanced ring makes the peek stale).
        let Some(head) = self.inner.peek_used() else {
            self.peeked = None;
            return Err(Error::NotReady);
        };
        if self.pending[pos].queue_token != head {
            self.peeked = None;
            return Err(Error::WrongToken);
        }
        let entry = self.pending.remove(pos).expect("position checked");
        // Chain-reuse invariant (c3a, carried): same counts and same
        // (ptr, len) per segment as recorded at add time; the snapshot is
        // compared, never dereferenced — the caller's re-presented slices
        // are what reaches the vendor unmapping.
        let matches = entry.readable.len() == readable.len()
            && entry.writable.len() == writable.len()
            && entry
                .readable
                .iter()
                .zip(readable)
                .all(|((p, n), b)| *p == b.as_ptr() && *n == b.len())
            && entry
                .writable
                .iter()
                .zip(writable.iter_mut())
                .all(|((p, n), b)| *p == b.as_ptr() && *n == b.len());
        if !matches {
            self.pending.insert(pos, entry);
            self.peeked = Some(caller_token);
            return Err(Error::InvalidParam);
        }
        // SAFETY: the caller re-presented the exact submitted slices
        // (snapshot-verified above) and the head check guarantees this
        // entry is the used-ring head, so pop_used's unmapping targets
        // precisely what add() mapped.
        let result = unsafe { self.inner.pop_used(entry.queue_token, readable, writable) };
        match result {
            Ok(len) => {
                self.peeked = None;
                Ok(len)
            }
            Err(error) => {
                // Restore the outstanding entry and the peek state so the
                // caller can retry after re-peeking (lost entries would
                // leak DMA backing at del_vqs time).
                self.pending.insert(pos, entry);
                self.peeked = Some(caller_token);
                Err(error)
            }
        }
    }

    fn discard_used(&mut self, _direction: BufferDirection, _addr: PhysAddr, _len: u32) {
        // No consumer yet in c3a; the blk protocol transplant wires the
        // abandon path (peek_used-style reclaim without a pop).
    }

    unsafe fn discard_chain<'r: 'w, 'w>(
        &mut self,
        caller_token: usize,
        readable: &'w [&'r [u8]],
        writable: &'w mut [&'w mut [u8]],
    ) -> VirtioResult<bool> {
        // Abandon channel family, member 2 (design §c4 ruling B). The
        // sweep retires the shell-side bookkeeping so del_vqs/drop take
        // the free path, not the lost-owner retention.
        //
        // c8 correction (xreview Ld66f0d3): the ruling-B claim "no
        // per-chain vendor plumbing is needed because the ring dies
        // with the handle" was WRONG — dropping the ring leaves the
        // descriptors recycled-but-unshared: the DMA mappings never get
        // their unshare and the vendor's in_use table stays dirty for
        // any queue that outlives this handle. The vendor HAS the
        // plumbing (`detach_unused_buffer`, queue.rs:771): it recycles
        // the descriptor chain and unshares the exact buffers. Call it
        // before retiring the pending entry, presenting the caller's
        // re-published buffer set (the add-chain contract).
        let pos = self
            .pending
            .iter()
            .position(|p| p.caller_token == caller_token);
        let Some(pos) = pos else {
            return Ok(false);
        };
        let entry = self.pending.remove(pos).expect("position just found");
        // SAFETY: the caller guarantees the device stopped accessing this
        // queue (reset completed) and never uses it again, and presents
        // the exact buffers (same addresses and lengths) published by the
        // add that returned this token — the contract mirrors pop_used's.
        let detached = unsafe {
            self.inner
                .detach_unused_buffer(entry.queue_token, readable, writable)
        };
        if !detached {
            // The vendor no longer tracks this head (already recycled by
            // pop_used or never published): the pending entry was stale;
            // the bookkeeping removal above is the whole effect.
            return Ok(false);
        }
        Ok(true)
    }

    fn restore_empty(&mut self) -> VirtioResult<()> {
        // The reset handshake lives in the device layer (vendor
        // device/blk.rs:124-143 shape: status-empty + spin acknowledgement
        // before this call); the queue handle republishes its existing
        // rings through the shared transport core and touches neither the
        // ring's DMA backing nor the ISR dispatch slot (slot invariant,
        // design §2 v3 point 2).
        let mut guard = self.core.lock();
        // SAFETY: the caller completed a device-level reset, no submission
        // is outstanding (the vendor checks `num_used` and answers
        // NotReady otherwise), and producers stay excluded until this
        // returns — all three preconditions are the trait contract.
        unsafe { self.inner.restore_empty(&mut *guard) }
    }
}

/// Shared ISR dispatch table: one slot per Irq-mode queue.
type Handlers = SpinNoIrq<Vec<Option<Arc<dyn Fn() + Send + Sync>>>>;

/// The transport shell: register core + device interrupt + queue slots.
///
/// Queue depth is resolved per-queue at `find_vqs` from each
/// [`QueueSpec::depth`] intersected with the device advertisement, so the shell
/// is not monomorphized over a depth: one shell type per transport/HAL/DMA
/// triple, matching Linux's single `virtio_device`.
pub struct OpsShell<V, H, B>
where
    V: Transport + Send + 'static,
    H: Hal,
    B: DmaBackend,
{
    /// Single transport instance shared by the shell (ISR ack, doorbells)
    /// and every queue handle; no `V: Clone` requirement.
    core: Arc<SpinNoIrq<V>>,
    irq_resource: Option<IrqResource>,
    backend: B,
    provider: &'static dyn IrqOp,
    device_irq: Option<DevIrq>,
    /// Interrupt topology declared by the assembler (c8 xreview
    /// Ldd04039): DirectScan skips the spec-invalid ISR gate under MSI-X.
    delivery: InterruptDelivery,
    handlers: Arc<Handlers>,
    // Derived by begin_init from the negotiated bits (VirtQueue construction
    // needs them exactly once, stored for find_vqs).
    negotiated_indirect: bool,
    negotiated_event_idx: bool,
    negotiated_access_platform: bool,
    _hal: core::marker::PhantomData<H>,
}

impl<V, H, B> OpsShell<V, H, B>
where
    V: Transport + Send + 'static,
    H: Hal + Send + 'static,
    B: DmaBackend + Clone + Send + Sync + 'static,
{
    /// Builds the shell from transport-owned services. The IRQ resource and
    /// DMA backend were resolved by the platform layer from the transport
    /// capability (purity gate: only this constructor sees them).
    pub fn new(
        transport: V,
        irq_resource: Option<IrqResource>,
        backend: B,
        provider: &'static dyn IrqOp,
    ) -> Self {
        Self {
            core: Arc::new(SpinNoIrq::new(transport)),
            irq_resource,
            backend,
            provider,
            device_irq: None,
            delivery: InterruptDelivery::SharedIsrFanout,
            handlers: Arc::new(SpinNoIrq::new(Vec::new())),
            negotiated_indirect: false,
            negotiated_event_idx: false,
            negotiated_access_platform: false,
            _hal: core::marker::PhantomData,
        }
    }

    /// Declares the interrupt delivery topology for this shell's ISR shim
    /// (c8): the PCI net arm passes DirectScan when the transport
    /// negotiated MSI-X; every other construction keeps the default
    /// SharedIsrFanout (INTx vendor equivalence).
    pub fn with_interrupt_delivery(mut self, delivery: InterruptDelivery) -> Self {
        self.delivery = delivery;
        self
    }

    /// Preserves the ResError family across the seam (c8, xreview
    /// L3d60861): a Busy answer must stay ResourceBusy so activation
    /// surfaces real contention instead of a generic Io.
    fn res_to_driver_error(error: ResError) -> DriverError {
        match error {
            ResError::Busy | ResError::AlreadyExists => DriverError::ResourceBusy,
            ResError::NoMemory => DriverError::NoMemory,
            ResError::InvalidResource => DriverError::InvalidInput,
            ResError::Unsupported => DriverError::Unsupported,
            ResError::BadState
            | ResError::NotFound
            | ResError::MappingFailed
            | ResError::Io
            | ResError::Interrupted => DriverError::Io,
        }
    }

    /// Installs the device-level ISR shim (Linux vring_interrupt shape): one
    /// acknowledge at the shared register, then dispatch to every armed queue.
    /// Idempotent (Q4: exactly one registration per device).
    fn ensure_isr_shim(&mut self) -> DriverResult<()> {
        if self.device_irq.is_some() {
            return Ok(());
        }
        let resource = self.irq_resource.ok_or(DriverError::Unsupported)?;
        let handlers = self.handlers.clone();
        let ack_core = self.core.clone();
        let direct_scan = self.delivery == InterruptDelivery::DirectScan;
        let irq = DevIrq::request_with(
            self.provider,
            resource,
            Arc::new(move |_number| {
                if direct_scan {
                    // MSI-X vector mode (c8 Ldd04039): the vector fired for
                    // queue activity. Do not read the ISR register at all
                    // — virtio 1.x §2.1.2 declares it invalid under MSI-X
                    // — and dispatch on the vector's meaning directly
                    // (Linux vring_interrupt per-vector shape).
                    for cb in handlers.lock().iter().flatten() {
                        cb();
                    }
                    return IrqEvent::HANDLED;
                }
                let status = ack_core.lock().ack_interrupt();
                if status.is_empty() {
                    return IrqEvent::NOT_HANDLED;
                }
                // Mirrors the retired device-level handle(): spurious or
                // config-only interrupts are consumed without queue dispatch.
                if status.contains(InterruptStatus::QUEUE_INTERRUPT) {
                    for cb in handlers.lock().iter().flatten() {
                        cb();
                    }
                }
                IrqEvent::HANDLED
            }),
        )
        .map_err(Self::res_to_driver_error)?;
        self.device_irq = Some(irq);
        Ok(())
    }
}

impl<V, H, B> VirtioDeviceOps for OpsShell<V, H, B>
where
    V: Transport + Send + 'static,
    H: Hal + Send + 'static,
    B: DmaBackend + Clone + Send + Sync + 'static,
{
    type Queue = OpsQueue<V, H, B>;

    fn device_type(&self) -> DeviceType {
        self.core.lock().device_type()
    }

    fn interrupt_present(&self) -> bool {
        // A line resource exists for the shim (registered for real at the
        // first Irq-mode find_vqs; net's mode decision runs at that call
        // boundary and keeps the same answer either way).
        self.irq_resource.is_some()
    }

    fn interrupt_line(&self) -> Option<usize> {
        self.irq_resource.map(|resource| resource.virq().raw())
    }

    fn begin_init(&mut self, supported: u64) -> u64 {
        // Order replicates the vendor Transport::begin_init exactly (vendor
        // transport/mod.rs:119-154): empty, ACKNOWLEDGE, +DRIVER as separate
        // writes (spec; devices like Firecracker reject combined writes),
        // read, truncate-intersect, publish, FEATURES_OK, guest page size.
        let mut t = self.core.lock();
        t.set_status(DeviceStatus::empty());
        t.set_status(DeviceStatus::ACKNOWLEDGE);
        t.set_status(DeviceStatus::ACKNOWLEDGE | DeviceStatus::DRIVER);
        let device_bits = t.read_device_features();
        let negotiated = device_bits & supported;
        debug_assert!(
            device_bits & VERSION_1_BIT == 0 || negotiated & VERSION_1_BIT != 0,
            "driver must accept VIRTIO_F_VERSION_1 when offered"
        );
        t.write_driver_features(negotiated);
        t.set_status(DeviceStatus::ACKNOWLEDGE | DeviceStatus::DRIVER | DeviceStatus::FEATURES_OK);
        t.set_guest_page_size(4096);
        // VIRTIO_RING_F_INDIRECT_DESC=28, RING_EVENT_IDX=29, ACCESS_PLATFORM=33
        // (vendor device/common.rs:17-31).
        self.negotiated_indirect = negotiated & (1 << 28) != 0;
        self.negotiated_event_idx = negotiated & (1 << 29) != 0;
        self.negotiated_access_platform = negotiated & (1 << 33) != 0;
        negotiated
    }

    fn finish_init(&mut self) {
        // r7d (xreview La11c33e35): delegate to the vendor Transport's own
        // default method (transport/mod.rs:157) instead of re-spelling the
        // status bits — one source of truth for the DRIVER_OK handshake.
        self.core.lock().finish_init();
    }

    fn status(&self) -> DeviceStatus {
        self.core.lock().get_status()
    }

    fn set_status(&mut self, status: DeviceStatus) {
        self.core.lock().set_status(status);
    }

    fn reset(&mut self) {
        self.core.lock().reset();
    }

    fn ack_interrupt(&self) -> crate::InterruptStatus {
        // Device-wide ISR acknowledge through the shared core (blk suspend
        // building block, vendor device/blk.rs:112 shape).
        self.core.lock().ack_interrupt()
    }

    fn config_generation(&self) -> u32 {
        self.core.lock().read_config_generation()
    }

    unsafe fn read_config<T>(&self, offset: usize) -> VirtioResult<T>
    where
        T: Copy + Default + IntoBytes + Immutable + FromBytes,
    {
        self.core.lock().read_config_space(offset)
    }

    unsafe fn write_config<T>(&mut self, offset: usize, value: &T) -> VirtioResult<()>
    where
        T: IntoBytes + FromBytes + Copy + Debug + Immutable,
    {
        self.core.lock().write_config_space(offset, *value)
    }

    fn max_queue_size(&mut self, index: u16) -> u32 {
        self.core.lock().max_queue_size(index)
    }

    fn find_vqs(&mut self, specs: &[QueueSpec]) -> DriverResult<Vec<Self::Queue>> {
        // Queue rings are allocated with sleepable-probe context requirements
        // (the coherent allocator rejects atomic contexts outright), and no
        // ISR can exist before the shim is published below, so the transport
        // is reached through `Arc::get_mut` WITHOUT the spinlock: exactly the
        // order the retired try_new_irq used (build every queue, then
        // register the handler).
        let backend = self.backend.clone();
        let mut inner_queues: Vec<(u16, usize, VirtQueue<H, B>)> = Vec::new();
        for spec in specs {
            let slot = {
                let mut table = self.handlers.lock();
                table.push(None);
                table.len() - 1
            };
            let Some(core) = Arc::get_mut(&mut self.core) else {
                // A published shim (or an earlier queue handle) holds the
                // transport Arc: ring allocation cannot run under the
                // spinlock. This call is the re-establishment refusal
                // (design §2 v3 point 1): resume reuses rings through
                // restore_empty, reopen gets a fresh instance.
                return Err(DriverError::Unsupported);
            };
            let transport = core.get_mut();
            // Run-time depth (Linux `vring_create_virtqueue` semantics): the
            // driver requests `QueueSpec::depth` as a ceiling, the device
            // caps it at its advertised `max_queue_size`, and a split ring
            // must be a power of two (virtio 1.x §2.6, the wrap mask is
            // `num - 1`), so the effective size is the largest power of two
            // at or below that minimum. This replaces the former
            // `{16,64,128,256}` compile-time ladder with a single runtime
            // selection: one monomorph per backend, the exact depth the
            // device offers (an advertised power-of-two size is used verbatim).
            let want = u32::from(spec.depth).min(transport.max_queue_size(spec.index));
            if want == 0 {
                return Err(DriverError::Unsupported);
            }
            let num = (1u32 << want.ilog2()) as u16;
            let inner = VirtQueue::new_with_dma(
                transport,
                spec.index,
                num,
                self.negotiated_indirect,
                self.negotiated_event_idx,
                self.negotiated_access_platform,
                backend.clone(),
            )
            .map_err(as_driver_error)?;
            inner_queues.push((spec.index, slot, inner));
        }
        // Every ring exists before any Arc clone is handed out (get_mut
        // requires uniqueness), and before the shim is published.
        let queues = inner_queues
            .into_iter()
            .map(|(idx, slot, inner)| OpsQueue {
                inner: ManuallyDrop::new(inner),
                idx,
                shim_slot: slot,
                core: self.core.clone(),
                pending: VecDeque::new(),
                peeked: None,
            })
            .collect::<Vec<_>>();
        // Publish interrupts only after every ring exists: callbacks first,
        // then the single device-interrupt registration (Q4).
        let mut any_irq = false;
        for (spec, queue) in specs.iter().zip(queues.iter()) {
            if let IrqMode::Irq(cb) = &spec.mode {
                self.handlers.lock()[queue.shim_slot] = Some(cb.clone());
                any_irq = true;
            }
        }
        if any_irq {
            self.ensure_isr_shim()?;
        }
        Ok(queues)
    }

    fn del_vqs(&mut self, queues: Vec<Self::Queue>) {
        for queue in queues {
            // Hardening 1 (c4 ruling B): explicit teardown with chains
            // still outstanding means the consumer skipped the
            // post-reset discard sweep — the queue Drop below will take
            // the lost-owner retention path (safe but leaky). Make it
            // loud on first run instead of a silent pool shrink.
            if !queue.pending.is_empty() {
                log::warn!(
                    "possible ring leak: queue {} torn down with outstanding chains",
                    queue.idx
                );
            }
            // Queue teardown (unset + backing release, or retention while
            // submissions are outstanding) lives in OpsQueue::Drop; here we
            // only retire the ISR dispatch slots.
            let mut table = self.handlers.lock();
            if let Some(slot) = table.get_mut(queue.shim_slot) {
                *slot = None;
            }
        }
        if self.handlers.lock().iter().all(Option::is_none) {
            self.device_irq = None;
        }
    }
}
