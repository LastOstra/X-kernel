// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Device-owned requests. KBox allocations retain protocol and data memory
//! until DMA retirement.

use core::ptr::NonNull;
#[cfg(unittest)]
use core::sync::atomic::{AtomicUsize, Ordering};

use block::{
    BioOperation,
    completion::{BlockCompletionOperations, BlockCompletionStatus},
};
use intrusive_collections::{Adapter, DefaultLinkOps, LinkOps, LinkedList, LinkedListAtomicLink};
use kalloc_types::{KBox, KBoxPointerOps};
use virtio_drivers::Error;
use zerocopy::IntoBytes as _;

use super::{
    protocol::{BlkLimits, BlkReq, BlkResp, MAX_DATA_SEGMENTS, SECTOR_SIZE, req_type},
    *,
};
use crate::ops::VirtqueueOps;

/// Ceiling for the in-flight table: the token array is compile-time
/// sized to it (c7 replaced the heap slice with an array), while the
/// used depth is the established ring's `queue_depth()`, never larger.
const MAX_QUEUE_SIZE: usize = super::MAX_QUEUE_SIZE;

pub(super) struct VirtioRequest {
    links: LinkedListAtomicLink,
    header: BlkReq,
    response: BlkResp,
    request: block::Request,
    // A single sector is staged only if hardware cannot describe its fragments.
    bounce: Option<KBox<[u8]>>,
    result: DriverResult,
}

type RequestPointerOps = KBoxPointerOps<VirtioRequest>;
const REQUEST_POINTER_OPS: RequestPointerOps = KBoxPointerOps::new();

/// Adapter joining KBox ownership to the intrusive linked list (same
/// hand-rolled shape as the kdevice deferred queue: the crate macro only
/// supports owned pointers with blanket impls, not KBox).
#[derive(Clone, Copy)]
pub(super) struct RequestAdapter {
    link_ops: <LinkedListAtomicLink as DefaultLinkOps>::Ops,
    pointer_ops: RequestPointerOps,
}

impl RequestAdapter {
    pub(super) const NEW: Self = Self {
        link_ops: <LinkedListAtomicLink as DefaultLinkOps>::NEW,
        pointer_ops: REQUEST_POINTER_OPS,
    };
}

// SAFETY: the adapter is stateless (zero-sized ops); list access is
// serialized by the blk state lock that owns it.
unsafe impl Send for RequestAdapter {}
// SAFETY: see the Send justification above.
unsafe impl Sync for RequestAdapter {}

// SAFETY: intrusive-collections calls `get_link`/`get_value` only with
// pointers to live, uniquely-owned nodes of this list; every node is a
// KBox<VirtioRequest> whose `links` field is recovered via the exact
// `offset_of!`, and the two operations are mutual inverses (same shape
// as the kdevice deferred queue adapter, kalloc_types KBoxPointerOps).
unsafe impl Adapter for RequestAdapter {
    type LinkOps = <LinkedListAtomicLink as DefaultLinkOps>::Ops;
    type PointerOps = RequestPointerOps;

    unsafe fn get_value(&self, link: <Self::LinkOps as LinkOps>::LinkPtr) -> *const VirtioRequest {
        // SAFETY: intrusive-collections supplies a link pointer previously
        // produced by `get_link` for a live, list-owned node.
        unsafe { intrusive_collections::container_of!(link.as_ptr(), VirtioRequest, links) }
    }

    unsafe fn get_link(&self, value: *const VirtioRequest) -> <Self::LinkOps as LinkOps>::LinkPtr {
        debug_assert!(!value.is_null(), "adapter link value must be non-null");
        // SAFETY: the Adapter contract supplies a valid node pointer;
        // offset_of is the in-bounds offset of the embedded link field.
        let ptr = unsafe {
            (value as *const u8).add(core::mem::offset_of!(VirtioRequest, links))
                as *mut LinkedListAtomicLink
        };
        // SAFETY: in-bounds field pointer of a live allocation, non-null.
        unsafe { core::ptr::NonNull::new_unchecked(ptr) }
    }

    fn link_ops(&self) -> &Self::LinkOps {
        &self.link_ops
    }

    fn link_ops_mut(&mut self) -> &mut Self::LinkOps {
        &mut self.link_ops
    }

    fn pointer_ops(&self) -> &Self::PointerOps {
        &self.pointer_ops
    }
}

pub(super) type RequestList = LinkedList<RequestAdapter>;

/// Maps the device status byte's DriverError back onto the virtio Error
/// domain WITHOUT collapsing the distinction (reclaim re-derives Io vs
/// Unsupported from it): an UNSUPP status stays Unsupported, everything
/// else is IoError. Collapsing here would lose the observable difference
/// the retired vendor `resp.status.into()` preserved.
// r13 (xreview Le7104f9e): the status->Error->DriverError double hop was
// removed — BlkResp::result's DriverError goes straight onto the node as
// the bio's terminal outcome. No status byte ever reaches the virtio
// Error channel (which reclaim reads as ring semantics) again.
#[cfg(test)]
fn resp_to_virtio_error_retired() {}

/// c7 test seams: armed counts force the next node/bounce allocation to
/// fail through the production Err(request) channel (compiled only under
/// unittest, so production codegen and the abort-free contract are the
/// same code paths the tests drive).
#[cfg(unittest)]
pub(super) static TEST_FAIL_NEXT_NODE_ALLOC: AtomicUsize = AtomicUsize::new(0);
#[cfg(unittest)]
pub(super) static TEST_FAIL_NEXT_BOUNCE_ALLOC: AtomicUsize = AtomicUsize::new(0);

impl VirtioRequest {
    /// Builds the node; on allocation failure the request rides back to the
    /// submitter (the caller must complete it locally so no waiter dangles).
    fn new(mut request: block::Request, max_segments: usize) -> Result<KBox<Self>, block::Request> {
        let count = request.vectors_mut().len();
        let needs_bounce = count > max_segments
            && request
                .vectors_mut()
                .any(|vector| !vector.bytes().len().is_multiple_of(SECTOR_SIZE));
        // Deterministic allocation-failure seam (c7): a test arms the
        // counter and the next construction answers through the same
        // Err(request) channel the real allocator failure uses, pinning
        // the no-dangling-waiter contract without faulting the heap.
        #[cfg(unittest)]
        if TEST_FAIL_NEXT_NODE_ALLOC.swap(0, Ordering::Relaxed) > 0 {
            return Err(request);
        }
        let slot = match KBox::<Self>::new_uninit() {
            Ok(slot) => slot,
            Err(_) => return Err(request),
        };
        #[cfg(unittest)]
        if needs_bounce && TEST_FAIL_NEXT_BOUNCE_ALLOC.swap(0, Ordering::Relaxed) > 0 {
            drop(slot);
            return Err(request);
        }
        let bounce = if needs_bounce {
            match KBox::from_slice(&[0u8; SECTOR_SIZE]) {
                Ok(bounce) => Some(bounce),
                Err(_) => {
                    drop(slot);
                    return Err(request);
                }
            }
        } else {
            None
        };
        Ok(KBox::write(
            slot,
            Self {
                links: LinkedListAtomicLink::new(),
                header: BlkReq::default(),
                response: BlkResp::default(),
                request,
                bounce,
                result: Ok(()),
            },
        ))
    }

    fn finish(self) {
        self.request.complete(self.result);
    }

    // VirtIOBlk::new bounds max_segments by MAX_DATA_SEGMENTS; this adapter's
    // init_device ensures max_size can hold the single-sector fallback.
    // Select a sector-aligned prefix fitting the actual device segment limits.
    // This is deterministic until advance(), so completion rebuilds exactly the
    // submitted descriptor list, without retaining a second payload allocation.
    fn transfer_segments(
        &mut self,
        max_segments: usize,
        max_size: usize,
        output: &mut [Option<NonNull<[u8]>>],
    ) -> (usize, usize) {
        let operation = self.request.operation();
        let (mut count, mut len) = (0, 0);
        for mut vector in self.request.vectors_mut() {
            let segment = if operation == BioOperation::Read {
                NonNull::from(vector.bytes_mut().expect("validated read extent"))
            } else {
                NonNull::from(vector.bytes())
            };
            let mut offset = 0;
            while offset < segment.len() && count < max_segments {
                let size = (segment.len() - offset).min(max_size);
                let data = segment.as_ptr().cast::<u8>().wrapping_add(offset);
                output[count] = Some(NonNull::slice_from_raw_parts(
                    NonNull::new(data).unwrap(),
                    size,
                ));
                count += 1;
                len += size;
                offset += size;
            }
            if count == max_segments {
                break;
            }
        }
        let mut tail = len % SECTOR_SIZE;
        len -= tail;
        while tail != 0 {
            let segment = output[count - 1].take().unwrap();
            if segment.len() <= tail {
                tail -= segment.len();
                count -= 1;
            } else {
                output[count - 1] = Some(NonNull::slice_from_raw_parts(
                    segment.cast(),
                    segment.len() - tail,
                ));
                tail = 0;
            }
        }
        (count, len)
    }

    fn copy_sector(&mut self, to_bounce: bool) {
        let bytes = self.bounce.as_mut().expect("fragmented sector staging");
        let mut copied = 0;
        for mut vector in self.request.vectors_mut() {
            let len = vector.bytes().len().min(SECTOR_SIZE - copied);
            if to_bounce {
                bytes[copied..copied + len].copy_from_slice(&vector.bytes()[..len]);
            } else {
                vector.bytes_mut().expect("validated read extent")[..len]
                    .copy_from_slice(&bytes[copied..copied + len]);
            }
            copied += len;
            if copied == SECTOR_SIZE {
                break;
            }
        }
        assert_eq!(copied, SECTOR_SIZE);
    }

    // The node is raw-owned across calls; the device lock excludes all competing
    // submit/reclaim accesses. Completion runs only after peek_used resolved the
    // used head to THIS slot (caller_token = in_flight slot index; the chain
    // snapshot pins generations).
    //
    // Chain shape (c3a invariant): readable segments first (header, then data
    // for writes), writable tail (data for reads, then the 1-byte status LAST).
    fn transfer<Q: VirtqueueOps>(
        &mut self,
        queue: &mut Q,
        limits: &BlkLimits,
        slot: usize,
        completing: bool,
    ) -> Result<usize, Error> {
        if self.request.operation() == BioOperation::Flush {
            // Un-negotiated FLUSH never reaches here (dispatch completes it
            // locally, vendor flush_nb Ok(None) shape); negotiated flush is a
            // header + status chain with zero data.
            self.header = BlkReq::flush();
            let readables: [&[u8]; 1] = [self.header.as_bytes()];
            let mut writables: [&mut [u8]; 1] = [self.response.as_mut_bytes()];
            if !completing {
                // SAFETY: node-owned protocol storage, live until this slot retires.
                unsafe { queue.add_chain(&readables, &mut writables, slot) }?;
                queue.notify();
                return Ok(0);
            }
            // SAFETY: re-presenting this slot's exact submitted buffers.
            unsafe { queue.complete_used(slot, &readables, &mut writables) }?;
            // r13 (xreview Le7104f9e): the status byte is the bio's
            // terminal outcome (WouldBlock/Io/Unsupported in the
            // DriverError domain) — record it and retire normally.
            // Routing it through the virtio Error channel made a
            // NOT_READY *completion* look like a ring violation to
            // reclaim's error arm (slot restored, disk fast-failed).
            if let Err(status_error) = self.response.result() {
                self.result = Err(status_error);
            }
            let _ = limits;
            return Ok(0);
        }
        let sector = usize::try_from(self.request.sector()).map_err(|_| Error::InvalidParam)?;
        let mut segments = [None; MAX_DATA_SEGMENTS];
        let (mut count, mut len) =
            self.transfer_segments(limits.max_segments, limits.max_segment_size, &mut segments);
        let is_bounced = len == 0;
        if is_bounced {
            if !completing && self.request.operation() == BioOperation::Write {
                self.copy_sector(true);
            }
            segments[0] = Some(NonNull::from(
                &mut **self.bounce.as_mut().expect("fragmented sector staging"),
            ));
            count = 1;
            // A bounced transfer retires exactly one sector: the completion
            // path advances the request by this planned length (old
            // `Ok((token, len))` semantics; deleting this line previously
            // made bounce completions advance by zero and livelock).
            len = SECTOR_SIZE;
        }
        let is_read = self.request.operation() == BioOperation::Read;
        self.header = BlkReq::new(
            if is_read { req_type::IN } else { req_type::OUT },
            sector as u64,
        );
        // Build the data segment list once; the completion path re-presents
        // the EXACT same buffers (chain-reuse invariant, seam-enforced).
        let mut data: [&[u8]; MAX_DATA_SEGMENTS] = [&[][..]; MAX_DATA_SEGMENTS];
        let mut data_mut: [&mut [u8]; MAX_DATA_SEGMENTS] = core::array::from_fn(|_| &mut [][..]);
        if is_read {
            for (dst, segment) in data_mut.iter_mut().zip(&mut segments[..count]) {
                // SAFETY: validated read bios own these disjoint destinations;
                // no hardware accesses them before submission or after the
                // completion retires this slot.
                *dst = unsafe { segment.as_mut().unwrap().as_mut() };
            }
        } else {
            for (dst, segment) in data.iter_mut().zip(&segments[..count]) {
                // SAFETY: write sources remain initialized and shared-only;
                // request ownership retains them through descriptor retirement.
                *dst = unsafe { segment.unwrap().as_ref() };
            }
        }
        let header: &[u8] = self.header.as_bytes();
        let status: &mut [u8] = self.response.as_mut_bytes();
        if is_read {
            let readables: [&[u8]; 1] = [header];
            let mut writables: [&mut [u8]; MAX_DATA_SEGMENTS + 1] =
                core::array::from_fn(|_| &mut [][..]);
            for (dst, src) in writables.iter_mut().zip(data_mut) {
                *dst = src;
            }
            writables[count] = status;
            if !completing {
                // SAFETY: node-owned protocol storage + bio destinations, live
                // and unaliased until this slot retires (BlockRequests contract).
                unsafe { queue.add_chain(&readables, &mut writables[..count + 1], slot) }?;
                queue.notify();
                return Ok(slot);
            }
            // SAFETY: re-presenting this slot's exact submitted buffers.
            let _written =
                unsafe { queue.complete_used(slot, &readables, &mut writables[..count + 1]) }?;
            // r13 (xreview Le7104f9e): the status byte is the bio's
            // terminal outcome (WouldBlock/Io/Unsupported in the
            // DriverError domain) — record it and retire normally.
            // Routing it through the virtio Error channel made a
            // NOT_READY *completion* look like a ring violation to
            // reclaim's error arm (slot restored, disk fast-failed).
            if let Err(status_error) = self.response.result() {
                self.result = Err(status_error);
            }
            if is_bounced {
                self.copy_sector(false);
            }
            // Advancement is measured by the driver-derived segment plan
            // (old semantics preserved): a virtio-blk completion is
            // all-or-error per the submitted chain; used.len mixes status
            // bytes and is not a progress signal. Splits happen when the
            // DEVICE segment limits truncated this transfer, and the
            // request remainder is re-dispatched from pending.
            Ok(len)
        } else {
            let mut readables: [&[u8]; MAX_DATA_SEGMENTS + 1] = [&[][..]; MAX_DATA_SEGMENTS + 1];
            readables[0] = header;
            readables[1..count + 1].copy_from_slice(&data[..count]);
            let mut writables: [&mut [u8]; 1] = [status];
            if !completing {
                // SAFETY: node-owned protocol storage + request-owned sources,
                // live and unaliased until this slot retires.
                unsafe { queue.add_chain(&readables[..count + 1], &mut writables, slot) }?;
                queue.notify();
                return Ok(slot);
            }
            // SAFETY: re-presenting this slot's exact submitted buffers.
            let _written =
                unsafe { queue.complete_used(slot, &readables[..count + 1], &mut writables) }?;
            // r13 (xreview Le7104f9e): the status byte is the bio's
            // terminal outcome (WouldBlock/Io/Unsupported in the
            // DriverError domain) — record it and retire normally.
            // Routing it through the virtio Error channel made a
            // NOT_READY *completion* look like a ring violation to
            // reclaim's error arm (slot restored, disk fast-failed).
            if let Err(status_error) = self.response.result() {
                self.result = Err(status_error);
            }
            Ok(len)
        }
    }
}

/// Owns queued and submitted requests, including their protocol allocations.
pub(super) struct BlockRequests {
    pending: RequestList,
    // Token table sized to the established ring's own depth (device-advertised),
    // like Linux sizing the blk-mq tag set by virtqueue_get_vring_size. Each
    // occupied slot owns one KBox transferred before DMA publication; a token
    // must be a valid head index in the ring (vendor add_own indexes
    // descriptors by the token). `in_flight.len()` is the depth.
    in_flight: KBox<[Option<NonNull<VirtioRequest>>]>,
    // Stack of currently-free slot indices (blk-mq tag allocation). Alloc
    // pops from `free[..free_len]` and free pushes, both O(1); a slot lives
    // here exactly while its `in_flight` entry is `None`. Replaces the old
    // per-submit `O(depth)` linear scan for the first empty token.
    free: KBox<[usize]>,
    free_len: usize,
}

impl BlockRequests {
    // The table is allocated to the established ring's depth, so the tag
    // pool can no longer diverge from the hardware ring (the fixed
    // MAX_QUEUE_SIZE array + separate runtime `depth` field was a patch, not
    // a root fix). Callers construct with the queue's own `queue_depth()`.
    pub(super) fn new(descriptors: u16) -> DriverResult<Self> {
        let depth = usize::from(descriptors);
        assert!(depth != 0 && depth <= MAX_QUEUE_SIZE);
        // `Option<NonNull>` and `usize` are `Copy`, so both tables build from
        // a single prototype value. Allocation happens once at init in a
        // fallible context; OOM retires the submitter with NoMemory rather
        // than aborting (preserving the abort-free contract c7 kept).
        let in_flight = KBox::new_slice(None::<NonNull<VirtioRequest>>, depth)
            .map_err(|_| DriverError::NoMemory)?;
        let mut free = KBox::new_slice(0usize, depth).map_err(|_| DriverError::NoMemory)?;
        for (slot, entry) in free.iter_mut().enumerate() {
            *entry = slot;
        }
        Ok(Self {
            pending: RequestList::new(RequestAdapter::NEW),
            in_flight,
            free,
            free_len: depth,
        })
    }

    /// blk-mq tag alloc: the next free slot index, or `None` when every
    /// token is in flight (the vendor QueueFull path).
    fn alloc_slot(&mut self) -> Option<usize> {
        if self.free_len == 0 {
            return None;
        }
        self.free_len -= 1;
        Some(self.free[self.free_len])
    }

    /// Return `slot` to the free-tag stack. Invariant: called exactly when a
    /// token stops owning a request, so `slot` is on the stack iff its
    /// `in_flight` entry is `None`.
    fn release_slot(&mut self, slot: usize) {
        self.free[self.free_len] = slot;
        self.free_len += 1;
    }

    /// c8/r4 ring-violation fallback: move every unfinished node —
    /// queued (`pending`) and published (`in_flight`) — into `completed`
    /// with a terminal Io error, so every BIO waiter retires. Published
    /// chains are abandoned leak-clean: with the ring unattributable we
    /// neither unmap nor free device-touched memory (the sentinel log and
    /// the violation marker carry the diagnosis).
    pub(super) fn force_retire(&mut self, completed: &mut RequestList) {
        while let Some(mut node) = self.pending.pop_front() {
            node.result = Err(DriverError::Io);
            completed.push_back(node);
        }
        for slot in self.in_flight.iter_mut() {
            if let Some(pointer) = slot.take() {
                // SAFETY: the slot owns this allocation exclusively; the
                // node is retired exactly once (the slot is now None).
                let mut node = unsafe { KBox::from_raw(pointer.as_ptr()) };
                node.result = Err(DriverError::Io);
                completed.push_back(node);
            }
        }
        // Every token is now free; reset the tag stack to fully available so
        // the alloc/free invariant holds for any later use.
        for (slot, entry) in self.free.iter_mut().enumerate() {
            *entry = slot;
        }
        self.free_len = self.in_flight.len();
    }

    pub(super) fn is_drained(&self) -> bool {
        // O(1): a slot is free iff its token is `None`, so every token being
        // free is exactly `free_len == depth`.
        self.pending.is_empty() && self.free_len == self.in_flight.len()
    }

    fn dispatch<Q: VirtqueueOps>(
        &mut self,
        queue: &mut Q,
        limits: &BlkLimits,
        completed: &mut RequestList,
    ) {
        while let Some(mut node) = self.pending.pop_front() {
            if node.request.operation() == BioOperation::Flush && !limits.supports_flush {
                // Device has no flush: complete locally with zero submission
                // (vendor flush_nb Ok(None) shape, device/blk.rs:582-584).
                node.result = Ok(());
                completed.push_back(node);
                continue;
            }
            // O(1) tag alloc (blk-mq) instead of scanning for the first empty
            // token each submit.
            let Some(slot) = self.alloc_slot() else {
                // Token table full: the vendor QueueFull path, re-queued.
                self.pending.push_front(node);
                break;
            };
            // End the KBox's exclusive ownership before exposing protocol addresses;
            // no KBox move/retag occurs while hardware may access these bytes.
            let pointer = NonNull::new(KBox::into_raw(node)).expect("non-null request allocation");
            // SAFETY: this is the freshly transferred unique KBox, not yet submitted.
            // The device lock protects its transition into the owning token table.
            let node = unsafe { &mut *pointer.as_ptr() };
            let submitted = node.transfer(queue, limits, slot, false);
            match submitted {
                Err(Error::QueueFull) => {
                    // SAFETY: QueueFull publishes no descriptors. This pointer
                    // still owns the KBox transferred above, with no device access.
                    self.pending
                        .push_front(unsafe { KBox::from_raw(pointer.as_ptr()) });
                    // The token was never published, so hand it back.
                    self.release_slot(slot);
                    break;
                }
                Ok(_) => {
                    assert!(self.in_flight[slot].replace(pointer).is_none());
                }
                result => {
                    node.result = result.map(|_| ()).map_err(as_driver_error);
                    // SAFETY: an error has no live DMA references; ownership was
                    // never transferred into the token table.
                    completed.push_back(unsafe { KBox::from_raw(pointer.as_ptr()) });
                    self.release_slot(slot);
                }
            }
        }
    }

    // Drain every retired transfer, bounded only by the used ring reaching
    // empty -- like Linux virtblk_done, which has no fixed budget. The worst
    // case is the whole ring (queue_depth <= MAX_QUEUE_SIZE), the same bound
    // virtblk accepts with IRQs off; a budget smaller than the ring just
    // serialized deep completions into repeated re-raised softirq rounds.
    fn reclaim<Q: VirtqueueOps>(
        &mut self,
        queue: &mut Q,
        limits: &BlkLimits,
        completed: &mut RequestList,
    ) -> DriverResult {
        loop {
            let slot = match queue.peek_used() {
                Ok(Some(slot)) => slot,
                Ok(None) => break,
                Err(error) => {
                    // Unattributable used head: ring contract violation.
                    return Err(as_driver_error(error));
                }
            };
            // c8/r4 (xreview L36d806b175, CG-021): a used head naming an
            // out-of-range or unowned slot is external device input
            // breaking the ring/table mapping — not a proven internal
            // invariant. Answer Err instead of panicking: the caller
            // marks the violation, retires what reclaim already took,
            // and begin_close force-retires the rest (leak-clean).
            let owned = slot < self.in_flight.len();
            let pointer = match owned.then(|| self.in_flight[slot].take()).flatten() {
                Some(pointer) => pointer,
                None => return Err(DriverError::BadState),
            };
            // SAFETY: the slot owns this allocation. peek_used ended device
            // writes; the held lock excludes other reclaimers. The raw owner is
            // retained until complete_used proves descriptor/mapping retirement.
            let node = unsafe { &mut *pointer.as_ptr() };
            let result = node.transfer(queue, limits, slot, true);
            node.result = match result {
                Ok(len) => {
                    node.request
                        .advance(len)
                        .expect("retired sector-aligned prefix");
                    node.result
                }
                Err(Error::IoError) => Err(DriverError::Io),
                Err(Error::Unsupported) => Err(DriverError::Unsupported),
                // r12 (xreview SD-012 D1 — the third CG-021 panic this
                // ticket left standing): an unattributable completion
                // error is external-input ambiguity, not an internal
                // invariant. Put the slot back untouched (no node frees,
                // no buffer returns), surface Err — the violation lane
                // (reset → force-retire) owns the eventual retirement.
                Err(error) => {
                    log::error!("virtio block: descriptor reclamation failed: {error:?}");
                    self.in_flight[slot].replace(pointer);
                    return Err(as_driver_error(error));
                }
            };
            // SAFETY: complete_used retired the original buffers; reconstruct
            // the sole KBox owned by the slot and transfer it to terminal
            // callbacks.
            let node = unsafe { KBox::from_raw(pointer.as_ptr()) };
            if node.result.is_ok() && !node.request.is_data_complete() {
                self.pending.push_back(node);
            } else {
                completed.push_back(node);
            }
            // The token has stopped owning a request (retired to pending for a
            // split-resubmit or to completed), so its slot returns to the tag
            // stack. `take` above already cleared `in_flight[slot]`.
            self.release_slot(slot);
        }
        Ok(())
    }
}

impl<D: VirtioDeviceOps> VirtIoBlkDev<D> {
    pub(super) fn finish_requests(&self, mut completed: RequestList) {
        while let Some(node) = completed.pop_front() {
            KBox::into_inner(node).finish();
            let notification = {
                let mut state = self.state.lock();
                state.active_requests -= 1;
                if state.active_requests == 0 && !state.is_accepting {
                    state.drain_notification.take()
                } else {
                    None
                }
            };
            if let Some(notification) = notification {
                notification.notify_completion();
            }
        }
    }
}

impl<D: VirtioDeviceOps> block::BlkMqOperations for VirtIoBlkDev<D> {
    fn queue_rq(&self, request: block::Request) {
        let node = match VirtioRequest::new(request, self.limits.max_segments) {
            Ok(node) => node,
            Err(request) => {
                // Node allocation failed: retire the BIO through the same
                // complete() lane the other terminal failures use so no
                // waiter dangles on an unqueued request.
                request.complete(Err(DriverError::NoMemory));
                return;
            }
        };
        let mut completed = RequestList::new(RequestAdapter::NEW);
        {
            let mut state = self.state.lock();
            // r7a/F4 (xreview L7efaa52e3): after a used-ring violation no
            // submission can ever complete, so admitting one would just
            // create another dangling waiter. Fail fast with Io instead
            // (close's violation lane is the recovery path).
            if state.ring_violated {
                drop(state);
                KBox::into_inner(node)
                    .request
                    .complete(Err(DriverError::Io));
                return;
            }
            if !state.is_accepting {
                drop(state);
                KBox::into_inner(node)
                    .request
                    .complete(Err(DriverError::Io));
                return;
            }
            state.active_requests += 1;
            let BlockState {
                queue,
                requests,
                is_irq_driven,
                ring_violated,
                ..
            } = &mut *state;
            let queue = queue.as_mut().expect("accepting transport");
            let limits = self.limits;
            requests.pending.push_back(node);
            requests.dispatch(queue, &limits, &mut completed);
            if !*is_irq_driven {
                // Early boot has no completion executor. Poll the same owned
                // queue to retirement; no second request or waiting object.
                while !requests.is_drained() {
                    // The polling loop owns the queue exclusively (the shell
                    // registered no ISR for Polled mode); a reclaim error
                    // here is a ring contract violation — external device
                    // input, not a proven internal invariant (c8/r4,
                    // xreview L4e965c89: CG-021). Stop spinning, mark the
                    // violation, and force-retire every outstanding node
                    // with Io so the boot submitter's BIO never dangles;
                    // the ring stays leak-clean for the sentinel log.
                    if requests.reclaim(queue, &limits, &mut completed).is_err()
                    {
                        log::error!(
                            "virtio block: boot polling hit a ring violation; retiring \
                             outstanding requests with Io"
                        );
                        *ring_violated = true;
                        requests.force_retire(&mut completed);
                        break;
                    }
                    requests.dispatch(queue, &limits, &mut completed);
                    core::hint::spin_loop();
                }
            }
        }
        self.finish_requests(completed);
    }
}

impl<D: VirtioDeviceOps> BlockCompletionOperations for VirtIoBlkDev<D> {
    fn process_completed_requests(&self) -> BlockCompletionStatus {
        let mut completed = RequestList::new(RequestAdapter::NEW);
        let status;
        {
            let mut state = self.state.lock();
            let BlockState {
                queue,
                requests,
                ring_violated,
                ..
            } = &mut *state;
            let Some(queue) = queue else {
                return BlockCompletionStatus::CaughtUp;
            };
            let limits = self.limits;
            // Mirror Linux virtblk_done: mask delivery, drain the used ring to
            // empty, re-arm, and if a completion retired while we were unarmed,
            // drain again. The state lock serializes reclaimers, so this loop
            // bounds the un-armed interval rather than a work quota -- the
            // worst-case IRQ-off window is the ring depth, exactly the shape
            // virtblk accepts (it has no fixed completion budget).
            loop {
                queue.mask_interrupt();
                // A reclaim error (unattributable used head) is a ring contract
                // violation: surface CaughtUp, keep the tables untouched, and let
                // the host's error path retire the device — never guess.
                if let Err(error) = requests.reclaim(queue, &limits, &mut completed) {
                    log::error!("virtio block: reclaim failed: {error:?}");
                    // c8/r4: mark the violation so begin_close force-retires
                    // instead of deadlocking on the drain (L36d806b175). The
                    // nodes reclaim already took out of the tables can never
                    // be re-driven: retire them below (outside the lock) so
                    // their BIO waiters do not dangle either.
                    *ring_violated = true;
                    drop(state);
                    self.finish_requests(completed);
                    return BlockCompletionStatus::CaughtUp;
                }
                // reclaim returned with the used ring empty at its last peek;
                // re-arm and re-check for a completion that raced in during the
                // unarmed window (Linux reads enable_cb's return for this).
                queue.arm_interrupt();
                if !queue.has_used() {
                    break;
                }
            }
            // Replenishment uses existing request nodes and nonblocking
            // transport operations. No submitting task has to wake just to
            // advance the FIFO.
            requests.dispatch(queue, &limits, &mut completed);
            status = if queue.has_used() {
                BlockCompletionStatus::MorePending
            } else {
                BlockCompletionStatus::CaughtUp
            };
        }
        self.finish_requests(completed);
        status
    }
}

unittest::path_mod_test!(
    pub(super) mod requests_unittest,
    "../../ut-tests/blk_requests_unittest.rs",
);
