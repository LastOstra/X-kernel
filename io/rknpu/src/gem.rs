// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Buffer objects and the handle table that names them.
//!
//! The runtime allocates through `/dev/dma_heap/system`, hands the descriptor
//! over, and then addresses that buffer by an opaque token. Everything between
//! those two moments is here.
//!
//! Handles are per open file. The vendor driver isolates them the same way, and
//! it matters for the same reason it matters in DRM: a token is `u32` in the
//! ABI, so a shared space would let one client's guess name another's buffer.
//!
//! A handle wraps the shared object (`dmabuf::SharedDmaBuf`), not a concrete
//! heap buffer: a `PRIME_FD_TO_HANDLE` may name a buffer some other exporter
//! owns. Buffers created by `MEM_CREATE` additionally keep the concrete
//! `HeapBuffer`, because only those can be read through the kernel's linear map
//! and only those have an exporter bus address to report.

use alloc::{collections::BTreeMap, sync::Arc, vec::Vec};

use dmabuf::{SharedDmaBuf, heap::HeapBuffer};
use kspin::{SpinNoPreempt, static_lock};
use kvfs::{VfsError, VfsResult};
use log::warn;

/// Where synthetic mmap offsets start.
///
/// Zero: the offset is a byte position inside the notional region the card
/// represents, and the first handle sits on the first page. The card resolves
/// the offset to a buffer and hands `map_physical` that buffer's absolute
/// physical range, so the offset is a lookup key rather than an address the
/// mapper applies.
///
/// Zero is still never produced: handles start at 1, so the first offset is
/// one page in.
const MMAP_OFFSET_BASE: u64 = 0;

/// How far apart consecutive handles sit in the offset space.
///
/// `mmap` is page-granular whether we like it or not — the runtime calls
/// through musl, which rejects a non-page-aligned offset before the request
/// ever reaches the kernel. One page per handle is the cheapest encoding that
/// survives that.
const MMAP_OFFSET_SHIFT: u32 = 12;

/// Buffers one open file may hold at once.
///
/// The vendor driver caps this too. A cap rather than an unbounded table keeps
/// a runaway runtime from turning a handle leak into an out-of-memory kill.
const MAX_OBJECTS: usize = 64;

static_lock! {
    /// Buffers a failed submission may still be reading.
    ///
    /// A timeout wedges the engine because this port has no CRU reset provider:
    /// masking the interrupt line does not stop an in-flight core from DMAing
    /// through the task descriptors and their register-command stream. Returning
    /// EIO therefore cannot be followed by freeing those buffers. Keep every
    /// buffer the failed open file held, plus its task buffer, alive until the
    /// next boot/rebind; the alternative is a use-after-free in the NPU.
    static QUARANTINE: SpinNoPreempt<Vec<Object>> = SpinNoPreempt::new(Vec::new());
}

/// A buffer the caller holds a handle on.
///
/// The shared object is the ownership: the handle table holds one reference,
/// and every mapping of the buffer holds another through the VMA's keep-alive,
/// so the allocation outlives whichever of the two goes away first.
#[derive(Clone)]
pub(crate) struct Object {
    buf: SharedDmaBuf,
    /// Present only when this handle was created by `MEM_CREATE`.
    ///
    /// The generic object is enough for mapping, PRIME and sync; the concrete
    /// heap buffer is what lets the CPU read task descriptors and what carries
    /// the bus address the ABI reports.
    heap: Option<Arc<HeapBuffer>>,
}

/// The handle table of one open file.
pub(crate) struct HandleTable {
    next_id: u32,
    objects: BTreeMap<u32, Object>,
}

/// A freshly named buffer, as the ioctl layer reports it back.
pub(crate) struct Named {
    /// The opaque token: both `handle` and `obj_addr` in the ABI.
    pub(crate) id: u32,
    pub(crate) heap: Arc<HeapBuffer>,
}

impl Default for HandleTable {
    fn default() -> Self {
        Self::new()
    }
}

impl HandleTable {
    pub(crate) const fn new() -> Self {
        Self {
            next_id: 1,
            objects: BTreeMap::new(),
        }
    }

    /// Adopt `buf` and return the token that names it from now on.
    ///
    /// Ids start at 1: zero is the ABI's "no object", and a token that reads as
    /// absence is a bug waiting for the first caller who checks.
    /// Adopts borrowed handles; the caller keeps ownership so a full table
    /// never drops an export while the table lock is held.
    fn adopt(&mut self, buf: &SharedDmaBuf, heap: Option<&Arc<HeapBuffer>>) -> VfsResult<u32> {
        if self.objects.len() >= MAX_OBJECTS {
            return Err(VfsError::NoMemory);
        }
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(VfsError::NoMemory)?;
        self.objects.insert(
            id,
            Object {
                buf: buf.clone(),
                heap: heap.cloned(),
            },
        );
        Ok(id)
    }

    /// Adopt a buffer that this card allocated from the heap.
    pub(crate) fn insert_heap(&mut self, heap: &Arc<HeapBuffer>) -> VfsResult<Named> {
        let buf: SharedDmaBuf = heap.clone();
        let id = self.adopt(&buf, Some(heap))?;
        Ok(Named {
            id,
            heap: heap.clone(),
        })
    }

    /// Adopt a buffer some other exporter owns.
    pub(crate) fn insert_imported(&mut self, buf: &SharedDmaBuf) -> VfsResult<u32> {
        self.adopt(buf, None)
    }

    /// Resolve a token, or `None` if this file never held it.
    pub(crate) fn lookup(&self, id: u32) -> Option<SharedDmaBuf> {
        self.objects.get(&id).map(|object| object.buf.clone())
    }

    /// Resolve a token created by `MEM_CREATE`, whose bytes the CPU may read.
    pub(crate) fn lookup_heap(&self, id: u32) -> Option<Arc<HeapBuffer>> {
        self.objects.get(&id).and_then(|object| object.heap.clone())
    }

    /// Drops a token, returning the object so the caller can release it
    /// outside the table lock.
    ///
    /// Releasing a heap export may wait for DMA mapping/TLB work, which needs
    /// IRQ-enabled sleepable context; dropping it while this `SpinNoPreempt` is
    /// held would make `kdma` retain the pages instead.
    pub(crate) fn destroy(&mut self, id: u32) -> Option<Object> {
        self.objects.remove(&id)
    }

    /// Clones every live object so a failed submit can keep it alive.
    pub(crate) fn snapshot(&self) -> Vec<Object> {
        self.objects.values().cloned().collect()
    }

    /// The synthetic offset [`Self::resolve_offset`] will accept for `id`.
    ///
    /// A pure function of the token, so the offset table is the handle table
    /// and there is no second place for the two to disagree.
    pub(crate) fn offset_of(id: u32) -> u64 {
        MMAP_OFFSET_BASE + ((id as u64) << MMAP_OFFSET_SHIFT)
    }

    /// The buffer a mapping request for `offset` names, if this file holds it.
    pub(crate) fn resolve_offset(&self, offset: u64) -> Option<SharedDmaBuf> {
        let id = offset.checked_sub(MMAP_OFFSET_BASE)? >> MMAP_OFFSET_SHIFT;
        let id = u32::try_from(id).ok()?;
        self.lookup(id)
    }
}

/// Keeps `objects` alive after a failed submission.
///
/// The buffers may still be addressed by a core that could not be reset.
/// Deliberately never releases them: a timeout is exceptional, and returning
/// the memory while the hardware still holds its address is a use-after-free.
pub(crate) fn quarantine(objects: Vec<Object>) {
    if objects.is_empty() {
        return;
    }
    warn!(
        "rknpu: quarantining {} buffer(s) after a failed submit; no CRU reset",
        objects.len()
    );
    QUARANTINE.lock().extend(objects);
}

/// Allocates a physically contiguous buffer from the system heap.
///
/// The heap exporter zeroes and cleans the allocation before publishing it, so
/// the runtime never observes a previous owner's contents and a later
/// invalidation cannot revive them.
///
/// The caller names the buffer in a [`HandleTable`] afterwards. Allocation
/// itself must not run under that table's `SpinNoPreempt`: the DMA allocator may
/// wait for mapping/TLB work that needs interrupts enabled.
pub(crate) fn create(size_bytes: usize) -> VfsResult<Arc<HeapBuffer>> {
    dmabuf::heap::alloc("system", size_bytes)
}

/// The cache-maintenance operations `sync` needs, abstracted so the direction
/// rules can be tested without a live export.
pub(crate) trait SyncTarget {
    fn len_bytes(&self) -> usize;
    fn clean(&self) -> VfsResult<()>;
    fn invalidate(&self) -> VfsResult<()>;
}

/// Applies the requested directions to `target`.
///
/// The descriptor-level hooks operate on the whole export, so the range is
/// validated here but the maintenance covers the buffer. That is conservative
/// for a smaller range and cannot leave a dirty line outside it. Both
/// directions are independent: a caller may ask for either or both, matching
/// Linux's `rknpu_gem_sync_ioctl`; neither means "nothing to do".
pub(crate) fn sync_target(
    target: &dyn SyncTarget,
    offset: u64,
    size: u64,
    to_device: bool,
    from_device: bool,
) -> VfsResult<()> {
    let len_bytes = target.len_bytes();
    let end = offset.checked_add(size).ok_or(VfsError::InvalidInput)?;
    if offset > len_bytes as u64 || end > len_bytes as u64 {
        return Err(VfsError::InvalidInput);
    }
    if to_device {
        target.clean()?;
    }
    if from_device {
        target.invalidate()?;
    }
    Ok(())
}

/// Makes the caller's range coherent with a device. See [`sync_target`].
pub(crate) fn sync(
    buf: &SharedDmaBuf,
    offset: u64,
    size: u64,
    to_device: bool,
    from_device: bool,
) -> VfsResult<()> {
    struct Target<'a>(&'a SharedDmaBuf);

    impl SyncTarget for Target<'_> {
        fn len_bytes(&self) -> usize {
            self.0.window().len_bytes
        }

        fn clean(&self) -> VfsResult<()> {
            self.0.end_cpu_access(dmabuf::CpuAccess::Write)?;
            Ok(())
        }

        fn invalidate(&self) -> VfsResult<()> {
            self.0.begin_cpu_access(dmabuf::CpuAccess::Read)?;
            Ok(())
        }
    }

    sync_target(&Target(buf), offset, size, to_device, from_device)
}

#[cfg(unittest)]
unittest::path_mod_test!(tests, "../ut-tests/sync.rs");
