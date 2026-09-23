// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Inode size publication and cache teardown.

use memaddr::PAGE_SIZE_4K;

use super::AddressSpace;
use crate::{VfsError, VfsResult};

impl AddressSpace {
    /// Changes the backing file length through this address space.
    pub fn set_len(&self, len: u64) -> VfsResult<()> {
        let _invalidate_guard = self.invalidate_lock.write();
        self.ops.set_len(self, len)
    }

    /// Publishes `inode::i_size` and updates mapped/cache state in Linux order.
    ///
    /// Filesystem `set_len` implementations call this after preparing their
    /// backing-store mutation and before releasing blocks. The enclosing
    /// [`Self::set_len`] call holds the address-space invalidate lock
    /// exclusively. Shrink performs `i_size_write`, unmap, cache truncation,
    /// then a second unmap so a concurrent private COW fault cannot survive
    /// beyond the new EOF.
    pub fn truncate_setsize(&self, len: u64) -> VfsResult<()> {
        let inode = self.inode().ok_or(VfsError::InvalidInput)?;
        let old_len = inode.size();
        inode.set_size(len);
        self.truncate_pagecache(old_len, len);
        Ok(())
    }

    /// Publishes a backing-store size change made outside the split set-length path.
    pub(crate) fn truncate_setsize_after_backing_change(&self, len: u64) -> VfsResult<()> {
        let _invalidate_guard = self.invalidate_lock.write();
        self.truncate_setsize(len)
    }

    /// Drops cached folio coverage for `[start, end)` without changing the
    /// visible file length, mirroring Linux `truncate_pagecache_range()`.
    ///
    /// Fully covered folios are discarded, with dirty data dropped because
    /// the punch operation owns the discard. Boundary folios keep their
    /// uncovered bytes with the covered span zeroed and marked dirty, so a
    /// later writeback persists the zeros to the still-mapped boundary
    /// blocks.
    ///
    /// User mappings overlapping the range are invalidated before and after
    /// the cache mutation. This is a coherence measure, not a lifetime one:
    /// frames behind mapped PTEs are kept alive by the mm-side folio pins,
    /// so a PTE may safely outlive its folio's cache residency. The first
    /// pass narrows the window in which mappings still read the pre-punch
    /// folio, and the second pass clears PTEs faulted in during the window,
    /// converging each target mm to the punched state at its next drain
    /// boundary. A private COW copy installed in
    /// that window survives the punch — the mm-side anon object retains
    /// the page and refaults remap it — matching Linux, whose hole-punch
    /// unmap runs with `even_cows = 0` precisely so private COWed pages
    /// stay in the hole.
    ///
    /// Invalidation is page-granular: the head boundary page is skipped
    /// (hits round their start up to the next page), but an unaligned
    /// tail extends to the end of its page, so the tail boundary folio's
    /// PTEs are zapped where Linux contracts its punch unmap inward. The
    /// boundary folio survives with its covered span zeroed in place, so
    /// the wider zap costs only refaults, never data.
    ///
    /// # Caller contract
    ///
    /// Call this before the filesystem releases the hole's backing blocks
    /// (the ordering Linux documents for `truncate_pagecache_range()`).
    /// That ordering preserves data coherence, not memory safety: read
    /// faults are not excluded by the invalidate lock and may refill a
    /// folio mid-punch, which reads the hole's blocks while they are still
    /// allocated; frame lifetime is covered by the mm-side folio pins
    /// regardless of this ordering. The caller must also serialize the
    /// punch against buffered writers itself, as ext4 does with
    /// `inode_lock`; the invalidate lock taken here excludes only
    /// writeback and shared write faults.
    ///
    /// # Block granularity
    ///
    /// This operation is folio-granular. When the backing filesystem's
    /// block size is smaller than the page size, a folio kept as a
    /// boundary folio may contain blocks the filesystem frees within the
    /// same punch; this path cannot express such mid-folio block
    /// boundaries, so the filesystem must zero those blocks itself (the
    /// role of ext4's buffer-head path) and must expect writeback of the
    /// kept folio to re-allocate its freed blocks.
    pub fn truncate_pagecache_range(&self, start: u64, end: u64) -> VfsResult<()> {
        if end <= start {
            return Ok(());
        }
        let _invalidate_guard = self.invalidate_lock.write();
        self.invalidate_mappings_range(start, end);
        self.i_pages.punch_cached_folios(start, end);
        self.invalidate_mappings_range(start, end);
        Ok(())
    }

    /// Publishes the size accepted by `AddressSpaceOperations::write_end`.
    ///
    /// The caller must be the generic write path, which holds the inode data
    /// lock and has already prepared any cache bytes between the old EOF and
    /// the completed write. This is the Rust equivalent of an aops
    /// `write_end` implementation doing `i_size_write(mapping->host, len)`.
    pub fn write_end_set_size(&self, len: u64) -> VfsResult<()> {
        let inode = self.inode().ok_or(VfsError::InvalidInput)?;
        if len > inode.size() {
            inode.set_size(len);
        }
        Ok(())
    }

    fn truncate_pagecache(&self, old_len: u64, len: u64) {
        let invalid_start = (len < old_len).then(|| {
            len.div_ceil(PAGE_SIZE_4K as u64)
                .saturating_mul(PAGE_SIZE_4K as u64)
        });
        if let Some(start) = invalid_start {
            self.invalidate_mappings_from(start);
        }
        self.i_pages.resize_cached_folios(old_len, len);
        if let Some(start) = invalid_start {
            self.invalidate_mappings_from(start);
        }
    }

    /// Drops cached pages during final inode teardown.
    ///
    /// Ordinary invalidation still requires dirty data to be written back
    /// first, while final inode teardown may discard dirty cached pages because
    /// the inode is leaving the VFS lifecycle.
    pub fn evict(&self) -> VfsResult<()> {
        self.truncate_final()
    }

    /// Drops cached pages during final inode teardown.
    pub fn truncate_final(&self) -> VfsResult<()> {
        let _invalidate_guard = self.invalidate_lock.write();
        self.i_pages.truncate_final()?;
        Ok(())
    }
}
