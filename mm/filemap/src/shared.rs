// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::{collections::BTreeMap, sync::Arc, vec, vec::Vec};

use kerrno::{KError, KResult};
use khal::paging::{MappingFlags, PageSize, PageTableMut, PagingError};
use ksync::Mutex;
use kvfs::{FMode, VfsFile};
use memaddr::{MemoryAddr, PAGE_SIZE_4K, VirtAddr, VirtAddrRange};
use memfs::shmem;
use memspace::{
    FaultContext, ForkCloneTarget, InvalidateHandle, MmSpace, MsyncPolicy, MsyncRuntimeResult,
    VmArea, VmBackingInfo, VmBackingKind, VmRuntimeOps, VmRuntimeRef,
    backend::{FaultCompletion, FaultCompletionResult, map_paging_err, pages_in},
};
use pagecache::{Folio, PageIndex};

use crate::runtime::{SharedFileSourceAdapter, SharedFileSourceSpec};

/// Folio pins held while this mapping has a PTE referencing the folio's frame.
///
/// One entry per installed object page index. Entries are added when a fault
/// installs a PTE and removed only after the PTE was unmapped and its TLB
/// flush completed, so a page-cache removal cannot return a frame to the
/// allocator while hardware still references it. The table is shared with a
/// relocated runtime during `mremap`, letting the source mapping's teardown
/// keep pins the moved PTEs still need.
type PinnedFolios = Arc<Mutex<BTreeMap<PageIndex, Arc<Mutex<Folio>>>>>;

pub(crate) struct FileSharedRuntimeInner {
    source: SharedFileSourceAdapter,
    shared_ranges: Mutex<Vec<VirtAddrRange>>,
    writable_shared_ranges: Mutex<Vec<VirtAddrRange>>,
    pins: PinnedFolios,
}

impl FileSharedRuntimeInner {
    fn object_id(&self) -> vmobj::VmObjectId {
        self.source.object()
    }

    fn writable_pages(range: VirtAddrRange) -> usize {
        range.size() / PAGE_SIZE_4K
    }

    /// Drops the pins backing PTEs in `range` that were just unmapped and
    /// flushed. The last dropped pin releases its folio's frame, so this must
    /// run only after the page-table batch covering the unmapped entries
    /// finished flushing.
    fn drop_pins(&self, range: VirtAddrRange) {
        let start = self.source.start();
        let end = start + self.source.len();
        let first = range.start.max(start);
        let last = range.end.min(end);
        if first >= last {
            return;
        }
        let base = self.source.offset_page();
        let first_index = base + ((first - start) / PAGE_SIZE_4K) as u64;
        let end_index = base + (last - start).div_ceil(PAGE_SIZE_4K) as u64;
        self.pins
            .lock()
            .retain(|index, _| !(*index >= first_index && *index < end_index));
    }

    fn subtract_range(range: VirtAddrRange, covered: VirtAddrRange) -> Vec<VirtAddrRange> {
        let overlap_start = range.start.max(covered.start);
        let overlap_end = range.end.min(covered.end);
        if overlap_start >= overlap_end {
            return vec![range];
        }

        let mut remaining = Vec::new();
        if range.start < overlap_start {
            remaining.push(VirtAddrRange::new(range.start, overlap_start));
        }
        if overlap_end < range.end {
            remaining.push(VirtAddrRange::new(overlap_end, range.end));
        }
        remaining
    }

    fn missing_writable_ranges(
        range: VirtAddrRange,
        existing: &[VirtAddrRange],
    ) -> Vec<VirtAddrRange> {
        let mut missing = vec![range];
        for covered in existing {
            let mut next = Vec::new();
            for candidate in missing {
                next.extend(Self::subtract_range(candidate, *covered));
            }
            missing = next;
            if missing.is_empty() {
                break;
            }
        }
        missing
    }

    fn register_writable_shared_range(&self, range: VirtAddrRange) -> KResult {
        let mut ranges = self.writable_shared_ranges.lock();
        let missing = Self::missing_writable_ranges(range, &ranges);
        let pages = missing
            .iter()
            .map(|range| Self::writable_pages(*range))
            .sum();
        let file = self.source.file();
        file.verify_mode(FMode::WRITE)?;
        shmem::register_writable_shared_pages(file.path(), pages)?;
        ranges.extend(missing);
        Ok(())
    }

    fn register_shared_range(&self, range: VirtAddrRange) -> KResult {
        let mut ranges = self.shared_ranges.lock();
        let missing = Self::missing_writable_ranges(range, &ranges);
        let pages = missing
            .iter()
            .map(|range| Self::writable_pages(*range))
            .sum();
        shmem::register_shared_pages(self.source.file().path(), pages)?;
        ranges.extend(missing);
        Ok(())
    }

    fn unregister_shared_range(&self, range: VirtAddrRange) {
        let mut ranges = self.shared_ranges.lock();
        let mut remaining = Vec::new();
        let mut removed_pages = 0;
        for registered in ranges.drain(..) {
            let overlap_start = registered.start.max(range.start);
            let overlap_end = registered.end.min(range.end);
            if overlap_start >= overlap_end {
                remaining.push(registered);
                continue;
            }

            removed_pages += Self::writable_pages(VirtAddrRange::new(overlap_start, overlap_end));
            if registered.start < overlap_start {
                remaining.push(VirtAddrRange::new(registered.start, overlap_start));
            }
            if overlap_end < registered.end {
                remaining.push(VirtAddrRange::new(overlap_end, registered.end));
            }
        }
        *ranges = remaining;
        drop(ranges);
        shmem::unregister_shared_pages(self.source.file().path(), removed_pages);
    }

    fn unregister_writable_shared_range(&self, range: VirtAddrRange) {
        let mut ranges = self.writable_shared_ranges.lock();
        let mut remaining = Vec::new();
        let mut removed_pages = 0;
        for registered in ranges.drain(..) {
            let overlap_start = registered.start.max(range.start);
            let overlap_end = registered.end.min(range.end);
            if overlap_start >= overlap_end {
                remaining.push(registered);
                continue;
            }

            removed_pages += Self::writable_pages(VirtAddrRange::new(overlap_start, overlap_end));
            if registered.start < overlap_start {
                remaining.push(VirtAddrRange::new(registered.start, overlap_start));
            }
            if overlap_end < registered.end {
                remaining.push(VirtAddrRange::new(overlap_end, registered.end));
            }
        }
        *ranges = remaining;
        drop(ranges);
        shmem::unregister_writable_shared_pages(self.source.file().path(), removed_pages);
    }
}

#[derive(Clone)]
pub(crate) struct FileSharedRuntime(pub(crate) Arc<FileSharedRuntimeInner>);

impl FileSharedRuntime {
    pub fn object_id(&self) -> vmobj::VmObjectId {
        self.0.object_id()
    }

    fn check_flags(&self, flags: MappingFlags) -> KResult {
        let mut required_flags = FMode::empty();
        if flags.contains(MappingFlags::READ) {
            required_flags |= FMode::READ;
        }
        if flags.contains(MappingFlags::WRITE) {
            required_flags |= FMode::WRITE;
        }

        if !self.0.source.file().mode().contains(required_flags) {
            return Err(KError::PermissionDenied);
        }
        Ok(())
    }

    fn check_shared_writable_mapping_allowed(&self, flags: MappingFlags) -> KResult {
        if flags.contains(MappingFlags::WRITE) {
            shmem::check_shared_writable_mapping_allowed(self.0.source.file().path())?;
        }
        Ok(())
    }

    fn check_shared_write_fault_allowed(&self) -> KResult {
        shmem::check_shared_write_fault_allowed(self.0.source.file().path())?;
        Ok(())
    }

    fn file_len(&self) -> KResult<u64> {
        Ok(self.0.source.file().size())
    }

    fn cloned_runtime(
        &self,
        new_start: VirtAddr,
        new_mm_id: u64,
        new_aspace: &Arc<Mutex<MmSpace>>,
        invalidate: Option<InvalidateHandle>,
        pins: PinnedFolios,
    ) -> Arc<Self> {
        let invalidate =
            invalidate.unwrap_or_else(|| new_aspace.lock().invalidate_handle(new_aspace));
        let inner = Arc::new(FileSharedRuntimeInner {
            source: SharedFileSourceAdapter::new(
                self.0.source.file_arc(),
                SharedFileSourceSpec {
                    mm_id: new_mm_id,
                    start: new_start,
                    len: self.0.source.len(),
                    offset_page: self.0.source.offset_page(),
                    invalidate: invalidate.clone(),
                },
            ),
            shared_ranges: Mutex::new(Vec::new()),
            writable_shared_ranges: Mutex::new(Vec::new()),
            pins,
        });
        Arc::new(Self(inner))
    }
}

impl FileSharedRuntime {
    fn page_size(&self) -> PageSize {
        PageSize::Size4K
    }

    fn backing_info_impl(&self) -> VmBackingInfo {
        VmBackingInfo::new(
            VmBackingKind::FileShared {
                object: self.object_id(),
            },
            self.page_size(),
        )
    }

    fn map_impl(
        &self,
        range: VirtAddrRange,
        flags: MappingFlags,
        _pt: &mut PageTableMut,
    ) -> KResult {
        self.check_flags(flags)?;
        self.check_shared_writable_mapping_allowed(flags)?;
        self.0.register_shared_range(range)?;
        if flags.contains(MappingFlags::WRITE)
            && let Err(err) = self.0.register_writable_shared_range(range)
        {
            self.0.unregister_shared_range(range);
            return Err(err);
        }
        Ok(())
    }

    fn unmap_impl(&self, range: VirtAddrRange, pt: &mut PageTableMut) -> KResult {
        for addr in pages_in(range, PageSize::Size4K)? {
            match pt.unmap(addr) {
                Ok(_) | Err(PagingError::NotMapped) => {}
                Err(err) => {
                    warn!("Failed to unmap page {:?}: {:?}", addr, err);
                    return Err(map_paging_err(err));
                }
            }
        }
        self.0.unregister_shared_range(range);
        self.0.unregister_writable_shared_range(range);
        Ok(())
    }

    fn on_protect_impl(
        &self,
        range: VirtAddrRange,
        new_flags: MappingFlags,
        _pgtbl: &mut PageTableMut,
    ) -> KResult<MappingFlags> {
        self.check_flags(new_flags)?;
        self.check_shared_writable_mapping_allowed(new_flags)?;
        if new_flags.contains(MappingFlags::WRITE) {
            self.0.register_writable_shared_range(range)?;
        } else {
            self.0.unregister_writable_shared_range(range);
        }
        Ok(new_flags - MappingFlags::WRITE)
    }

    fn handle_fault_impl(
        &self,
        ctx: FaultContext,
        flags: MappingFlags,
        pgtbl: &mut PageTableMut,
    ) -> FaultCompletionResult {
        let addr = ctx.address().align_down(self.page_size());
        let page_file_offset = ctx.page_file_offset(addr).ok_or(KError::BadAddress)?;
        // A fault only fails once the faulting page itself starts at or past
        // EOF. Bytes beyond EOF inside the last mapped file page stay
        // zero-filled and faultable.
        if page_file_offset >= self.file_len()? {
            return Err(KError::BadAddress);
        }
        let pn = ctx.page_index().ok_or(KError::BadAddress)?;
        let mut populated = 0;
        let address_space = self.0.source.address_space();

        match pgtbl.query(addr) {
            Ok((_paddr, page_flags, _)) => {
                // first write fault, PTE already present.
                if ctx.access_flags().contains(MappingFlags::WRITE)
                    && !page_flags.contains(MappingFlags::WRITE)
                {
                    self.check_shared_write_fault_allowed()?;
                    address_space.page_mkwrite(pn, |arc, folio| {
                        // The PTE may still reference a folio that the page
                        // cache dropped after a punch or truncate while the
                        // zap was deferred; `page_mkwrite` re-fetches the
                        // current cached folio, so the remap must bind the
                        // fetched frame instead of the stale queried one.
                        pgtbl
                            .remap(addr, folio.paddr(), flags)
                            .map_err(map_paging_err)?;
                        // Re-pin the fetched folio, replacing the pin for the
                        // frame the remap moved off. The replaced pin may be
                        // the last reference to a detached folio, and another
                        // CPU can still hold a TLB entry for the old mapping,
                        // so flush before that reference can drop.
                        let released = self.0.pins.lock().insert(pn, arc.clone());
                        pgtbl.finish();
                        // flush TLB before drop folio
                        drop(released);
                        populated = 1;
                        KResult::Ok(())
                    })?;
                } else if page_flags.contains(ctx.access_flags()) {
                    populated = 1;
                }
            }
            Err(PagingError::NotMapped) => {
                address_space.with_folio_arc_or_create(pn, |arc, folio| {
                    pgtbl
                        .map(
                            addr,
                            folio.paddr(),
                            PageSize::Size4K,
                            flags - MappingFlags::WRITE,
                        )
                        .map_err(map_paging_err)?;
                    // Pin the frame before the PTE becomes reachable so a
                    // concurrent cache removal cannot free it while hardware
                    // still references the entry.
                    self.0.pins.lock().insert(pn, arc.clone());
                    populated = 1;
                    Ok(())
                })?;
            }
            Err(_) => return Err(KError::BadAddress),
        }

        Ok(FaultCompletion::from_populate((populated, None)))
    }

    fn msync_impl(
        &self,
        vma: &VmArea,
        range: VirtAddrRange,
        policy: MsyncPolicy,
    ) -> KResult<MsyncRuntimeResult> {
        // MS_ASYNC (and MS_INVALIDATE) are no-ops at the VMA level —
        // Linux never actually evicts or zaps pages for MS_INVALIDATE
        // because the page cache is globally coherent.
        if !policy.is_sync() {
            return Ok(MsyncRuntimeResult::Synced);
        }
        let object_start = vma
            .file_offset_for(range.start)
            .ok_or(KError::InvalidInput)?;
        self.0.source.file().writeback_mapping_range(
            object_start,
            range.size(),
            policy.is_data_only(),
        )?;
        Ok(MsyncRuntimeResult::Synced)
    }
}

impl VmRuntimeOps for FileSharedRuntime {
    fn backing_info(&self) -> VmBackingInfo {
        self.backing_info_impl()
    }

    fn map(&self, range: VirtAddrRange, flags: MappingFlags, pgtbl: &mut PageTableMut) -> KResult {
        self.map_impl(range, flags, pgtbl)
    }

    fn unmap(&self, range: VirtAddrRange, pgtbl: &mut PageTableMut) -> KResult {
        self.unmap_impl(range, pgtbl)
    }

    fn drop_pinned_folios(&self, range: VirtAddrRange) {
        self.0.drop_pins(range);
    }

    fn on_protect(
        &self,
        range: VirtAddrRange,
        flags: MappingFlags,
        pgtbl: &mut PageTableMut,
    ) -> KResult<MappingFlags> {
        self.on_protect_impl(range, flags, pgtbl)
    }

    fn handle_fault(
        &self,
        ctx: FaultContext,
        flags: MappingFlags,
        pgtbl: &mut PageTableMut,
    ) -> FaultCompletionResult {
        self.handle_fault_impl(ctx, flags, pgtbl)
    }

    fn msync(
        &self,
        vma: &VmArea,
        range: VirtAddrRange,
        policy: MsyncPolicy,
    ) -> KResult<MsyncRuntimeResult> {
        self.msync_impl(vma, range, policy)
    }

    fn relocate_for_mremap(
        &self,
        new_start: VirtAddr,
        new_mm_id: u64,
        aspace: &Arc<Mutex<MmSpace>>,
        invalidate: Option<InvalidateHandle>,
    ) -> KResult<Arc<dyn VmRuntimeOps>> {
        // `move_pages` relocates the source PTEs after this returns, so the
        // relocated runtime must keep holding their pins; the source
        // runtime's teardown must not release frames the moved PTEs map.
        Ok(self.cloned_runtime(
            new_start,
            new_mm_id,
            aspace,
            invalidate,
            self.0.pins.clone(),
        ))
    }

    fn clone_for_fork(
        &self,
        _range: VirtAddrRange,
        _flags: MappingFlags,
        _old_pgtbl: &mut PageTableMut,
        _new_pgtbl: &mut PageTableMut,
        target: ForkCloneTarget<'_>,
    ) -> KResult<Arc<dyn VmRuntimeOps>> {
        // Forked file mappings start with no PTEs: the child installs its own
        // through fresh faults, so its pins start empty rather than sharing
        // the parent's table (whose zaps would otherwise drop the child's).
        Ok(self.cloned_runtime(
            self.0.source.start(),
            target.new_mm_id,
            target.new_aspace,
            target.invalidate,
            Arc::new(Mutex::new(BTreeMap::new())),
        ))
    }
}

pub(crate) struct FileSharedRuntimeSpec {
    pub start: VirtAddr,
    pub len: usize,
    pub file: Arc<VfsFile>,
    pub offset: usize,
    pub mm_id: u64,
    pub invalidate: InvalidateHandle,
}

pub(crate) fn new_shared_runtime(spec: FileSharedRuntimeSpec) -> VmRuntimeRef {
    let offset_page = (spec.offset / PAGE_SIZE_4K) as u64;
    let inner = Arc::new(FileSharedRuntimeInner {
        source: SharedFileSourceAdapter::new(
            spec.file,
            SharedFileSourceSpec {
                mm_id: spec.mm_id,
                start: spec.start,
                len: spec.len,
                offset_page,
                invalidate: spec.invalidate.clone(),
            },
        ),
        shared_ranges: Mutex::new(Vec::new()),
        writable_shared_ranges: Mutex::new(Vec::new()),
        pins: Arc::new(Mutex::new(BTreeMap::new())),
    });
    VmRuntimeRef::new_file_shared(Arc::new(FileSharedRuntime(inner)))
}

#[cfg(unittest)]
mod tests {
    use alloc::{collections::BTreeMap, sync::Arc, vec, vec::Vec};

    use khal::{
        paging::{MappingFlags, PageSize},
        trap::PageFaultFlags,
    };
    use ksync::Mutex;
    use memaddr::{PAGE_SIZE_4K, VirtAddr};
    use memspace::{
        FileMappingInfo, MmObserver, MmSpace, VmArea, VmBackingKind, VmRuntimeOps, VmRuntimeRef,
    };
    use unittest::def_test;
    use vmobj::VmObjectId;

    use super::{FileSharedRuntime, FileSharedRuntimeInner};
    use crate::{
        new_file_private_vma,
        runtime::{SharedFileSourceAdapter, SharedFileSourceSpec},
        test_support::page_cache_file,
    };

    /// Maps `len` bytes of `file` shared into `aspace` at `start`, returning
    /// the runtime inner handle so tests can inspect its pin table.
    fn map_shared_folio_mapping(
        aspace: &Arc<Mutex<MmSpace>>,
        file: &Arc<kvfs::VfsFile>,
        start: usize,
        len: usize,
    ) -> Arc<FileSharedRuntimeInner> {
        let observer = MmObserver::new(aspace);
        // Both handles below lock `aspace`, so they must be evaluated before
        // the struct literal whose temporary guards would otherwise overlap
        // with `invalidate_handle`'s lock.
        let mm_id = aspace.lock().mm_id();
        let invalidate = observer.invalidate_handle();
        let inner = Arc::new(FileSharedRuntimeInner {
            source: SharedFileSourceAdapter::new(
                file.clone(),
                SharedFileSourceSpec {
                    mm_id,
                    start: VirtAddr::from_usize(start),
                    len,
                    offset_page: 0,
                    invalidate,
                },
            ),
            shared_ranges: Mutex::new(Vec::new()),
            writable_shared_ranges: Mutex::new(Vec::new()),
            pins: Arc::new(Mutex::new(BTreeMap::new())),
        });
        let runtime = FileSharedRuntime(inner.clone());
        let flags = MappingFlags::READ | MappingFlags::WRITE;
        let vma = VmArea::new(
            VirtAddr::from_usize(start),
            len,
            flags,
            flags,
            runtime.backing_info(),
            0,
            Some(FileMappingInfo {
                offset: 0,
                inode: file.inode().inode(),
                path: None,
            }),
        );
        aspace
            .lock()
            .map_runtime_vma(vma, false, VmRuntimeRef::new_file_shared(Arc::new(runtime)))
            .expect("install shared file mapping");
        inner
    }

    fn new_punchable_aspace() -> Arc<Mutex<MmSpace>> {
        Arc::new(Mutex::new(
            MmSpace::new_empty_user(VirtAddr::from_usize(0x4000), PAGE_SIZE_4K * 8)
                .expect("allocate test address space"),
        ))
    }

    fn seed_two_page_file(name: &str) -> Arc<kvfs::VfsFile> {
        let file = page_cache_file(name);
        let payload = vec![0x5au8; PAGE_SIZE_4K * 2];
        let mut pos = 0;
        file.write_from(&payload, &mut pos)
            .expect("seed shared mapping file");
        file
    }

    #[def_test]
    fn faulted_shared_folio_is_pinned_until_punched_and_drained() {
        let aspace = new_punchable_aspace();
        let file = seed_two_page_file("pin-deferred-punch");
        let inner = map_shared_folio_mapping(&aspace, &file, 0x4000, PAGE_SIZE_4K * 2);
        let page0 = VirtAddr::from_usize(0x4000);

        assert!(
            aspace
                .lock()
                .handle_page_fault(page0, PageFaultFlags::READ)
                .is_resolved()
        );
        let (paddr_before, ..) = aspace
            .lock()
            .page_table()
            .query(page0)
            .expect("fault installs the shared PTE");
        let pin_before = inner
            .pins
            .lock()
            .get(&0)
            .cloned()
            .expect("fault must pin the folio");

        // Hold the target's MmSpace lock so the punch's invalidation defers.
        {
            let target = aspace.lock();
            file.mapping()
                .truncate_pagecache_range(0, PAGE_SIZE_4K as u64)
                .expect("punch page-cache range");
            file.mapping().with_folio(0, |folio| {
                assert!(folio.is_none(), "punch must remove the cache entry");
            });
            assert!(
                inner.pins.lock().contains_key(&0),
                "deferred invalidation must keep the pin holding the frame"
            );
            let (paddr, ..) = target
                .page_table()
                .query(page0)
                .expect("stale PTE survives the deferred zap");
            assert_eq!(paddr, paddr_before);
        }

        // Any later VM operation on the target drains the deferred request.
        aspace
            .lock()
            .protect(page0, PAGE_SIZE_4K, MappingFlags::READ)
            .expect("drain via protect");
        assert!(
            aspace.lock().page_table().query(page0).is_err(),
            "drained zap must clear the stale PTE"
        );
        assert!(
            inner.pins.lock().is_empty(),
            "applied zap must release the folio pin"
        );

        // Refaulting installs a fresh folio and a fresh pin. The frame
        // address may repeat because the allocator can immediately reuse the
        // freed frame, so identity is asserted through the pin's folio
        // object rather than the physical address.
        assert!(
            aspace
                .lock()
                .handle_page_fault(page0, PageFaultFlags::READ)
                .is_resolved()
        );
        let pin_after = inner
            .pins
            .lock()
            .get(&0)
            .cloned()
            .expect("refault must pin the fresh folio");
        assert!(
            !Arc::ptr_eq(&pin_before, &pin_after),
            "refault must not resurrect the punched folio"
        );
        assert!(
            aspace.lock().page_table().query(page0).is_ok(),
            "refault installs a PTE"
        );
    }

    #[def_test]
    fn uncontended_punch_zaps_and_unpins_immediately() {
        let aspace = new_punchable_aspace();
        let file = seed_two_page_file("pin-uncontended-punch");
        let inner = map_shared_folio_mapping(&aspace, &file, 0x4000, PAGE_SIZE_4K * 2);
        let page0 = VirtAddr::from_usize(0x4000);

        assert!(
            aspace
                .lock()
                .handle_page_fault(page0, PageFaultFlags::READ)
                .is_resolved()
        );
        assert!(inner.pins.lock().contains_key(&0));

        file.mapping()
            .truncate_pagecache_range(0, PAGE_SIZE_4K as u64)
            .expect("punch page-cache range");
        assert!(
            aspace.lock().page_table().query(page0).is_err(),
            "synchronous invalidation must zap the PTE"
        );
        assert!(
            inner.pins.lock().is_empty(),
            "applied invalidation must release the pin"
        );
    }

    #[def_test]
    fn punch_keeps_folio_pinned_until_every_mapping_drains() {
        let aspace_a = new_punchable_aspace();
        let aspace_b = new_punchable_aspace();
        let file = seed_two_page_file("pin-two-mappings");
        let inner_a = map_shared_folio_mapping(&aspace_a, &file, 0x4000, PAGE_SIZE_4K * 2);
        let inner_b = map_shared_folio_mapping(&aspace_b, &file, 0x4000, PAGE_SIZE_4K * 2);
        let page0 = VirtAddr::from_usize(0x4000);

        assert!(
            aspace_a
                .lock()
                .handle_page_fault(page0, PageFaultFlags::READ)
                .is_resolved()
        );
        assert!(
            aspace_b
                .lock()
                .handle_page_fault(page0, PageFaultFlags::READ)
                .is_resolved()
        );
        let pin_a = inner_a
            .pins
            .lock()
            .get(&0)
            .cloned()
            .expect("A pinned folio 0");
        let pin_b = inner_b
            .pins
            .lock()
            .get(&0)
            .cloned()
            .expect("B pinned folio 0");
        assert!(
            Arc::ptr_eq(&pin_a, &pin_b),
            "both mappings must pin the same folio"
        );

        // Hold both targets' locks so both invalidations defer.
        {
            let _target_a = aspace_a.lock();
            let _target_b = aspace_b.lock();
            file.mapping()
                .truncate_pagecache_range(0, PAGE_SIZE_4K as u64)
                .expect("punch page-cache range");
        }

        aspace_a
            .lock()
            .protect(page0, PAGE_SIZE_4K, MappingFlags::READ)
            .expect("drain A");
        assert!(inner_a.pins.lock().is_empty());
        assert!(
            inner_b.pins.lock().contains_key(&0),
            "B's pin must keep the punched folio's frame alive"
        );

        aspace_b
            .lock()
            .protect(page0, PAGE_SIZE_4K, MappingFlags::READ)
            .expect("drain B");
        assert!(inner_b.pins.lock().is_empty());
    }

    #[def_test]
    fn write_fault_arms_writable_mapping_on_current_folio() {
        let aspace = new_punchable_aspace();
        let file = seed_two_page_file("pin-write-fault");
        let inner = map_shared_folio_mapping(&aspace, &file, 0x4000, PAGE_SIZE_4K * 2);
        let page0 = VirtAddr::from_usize(0x4000);

        assert!(
            aspace
                .lock()
                .handle_page_fault(page0, PageFaultFlags::READ)
                .is_resolved()
        );
        assert!(
            aspace
                .lock()
                .handle_page_fault(page0, PageFaultFlags::WRITE)
                .is_resolved()
        );
        let (_, pte_flags, _) = aspace
            .lock()
            .page_table()
            .query(page0)
            .expect("write fault keeps the PTE present");
        assert!(
            pte_flags.contains(MappingFlags::WRITE),
            "write fault must arm a writable PTE"
        );
        assert!(inner.pins.lock().contains_key(&0));
    }

    #[def_test]
    fn cached_file_read_observes_inode_mapping_write() {
        let file = page_cache_file("cached-read-mapping-write");
        let mut pos = 0;
        file.write_from(&b"old"[..], &mut pos).expect("seed file");
        file.mapping()
            .with_folio_or_create(0, |folio| {
                folio.data()[..3].copy_from_slice(b"new");
                folio.mark_dirty();
                Ok(())
            })
            .expect("page-cache write");

        let mut out = [0u8; 3];
        let mut pos = 0;
        let read = file
            .read_from(&mut out, &mut pos)
            .expect("cached read from mapping");

        assert_eq!(read, 3);
        assert_eq!(&out, b"new");
    }

    #[def_test]
    fn cached_file_write_updates_inode_mapping() {
        let file = page_cache_file("cached-write-mapping");
        let mut pos = 0;
        file.write_from(&b"mapping-owned"[..], &mut pos)
            .expect("cached write");

        let mut out = [0u8; 13];
        let out_len = out.len();
        let read = file
            .mapping()
            .with_folio_or_create(0, |folio| {
                out.copy_from_slice(&folio.data()[..out_len]);
                Ok(out_len)
            })
            .expect("mapping read");

        assert_eq!(read, out.len());
        assert_eq!(&out, b"mapping-owned");
    }

    #[def_test]
    fn shared_and_private_runtime_share_same_file_source_object() {
        let file = page_cache_file("shared-private-same-source");
        let payload = vec![0x5au8; PAGE_SIZE_4K];
        let mut pos = 0;
        let written = file
            .write_from(&payload[..], &mut pos)
            .expect("seed cached file with one page");
        assert_eq!(written, PAGE_SIZE_4K);
        let shared = FileSharedRuntimeInner {
            source: SharedFileSourceAdapter::new_without_view(
                file.clone(),
                1,
                VirtAddr::from_usize(0x10000),
                PAGE_SIZE_4K,
                0,
            ),
            shared_ranges: Mutex::new(Vec::new()),
            writable_shared_ranges: Mutex::new(Vec::new()),
            pins: Arc::new(Mutex::new(BTreeMap::new())),
        };
        let (_vma, private) = new_file_private_vma(
            VirtAddr::from_usize(0x20000),
            PAGE_SIZE_4K,
            PageSize::Size4K,
            file,
            0,
            Some(PAGE_SIZE_4K as u64),
            MappingFlags::READ | MappingFlags::WRITE,
        )
        .expect("private file vma");

        let shared_object = shared.object_id();
        let VmBackingKind::FilePrivate {
            file_object,
            anon_object,
            ..
        } = private.backing_info().kind()
        else {
            panic!("expected file-private backing kind");
        };

        assert_eq!(shared_object, file_object);
        assert!(matches!(shared_object, VmObjectId::File(_)));
        assert!(matches!(anon_object, VmObjectId::Anon(_)));
        assert_ne!(shared_object, anon_object);
    }

    #[def_test]
    fn shared_file_source_adapter_and_private_runtime_agree_on_file_object() {
        let file = page_cache_file("shared-source-adapter-same-file-object");
        let adapter = SharedFileSourceAdapter::new_without_view(
            file.clone(),
            7,
            VirtAddr::from_usize(0x30000),
            PAGE_SIZE_4K,
            0,
        );
        let (_vma, private) = new_file_private_vma(
            VirtAddr::from_usize(0x40000),
            PAGE_SIZE_4K,
            PageSize::Size4K,
            file,
            0,
            Some(PAGE_SIZE_4K as u64),
            MappingFlags::READ | MappingFlags::WRITE,
        )
        .expect("private file vma");

        let VmBackingKind::FilePrivate { file_object, .. } = private.backing_info().kind() else {
            panic!("expected file-private backing kind");
        };

        assert_eq!(adapter.object(), file_object);
    }
}
