// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Cached folio resize, range punch, and final teardown.

use kerrno::KResult;
use memaddr::PAGE_SIZE_4K;

use crate::{FolioBatch, MappingPages, PageIndex, mapping_pages::MappingPagesState};

impl MappingPages {
    /// Updates cached folios for a change in the owning inode's visible size.
    pub fn resize_cached_folios(&self, old_len: u64, len: u64) {
        let mut state = self.state.lock();
        if len == old_len {
            return;
        }

        if len >= old_len {
            if len > old_len {
                self.zero_growth_tail(&mut state, old_len, len);
            }
            return;
        }

        let first_truncated = len.div_ceil(PAGE_SIZE_4K as u64);
        Self::remove_folios_from(&mut state, first_truncated);

        let tail_index = len / PAGE_SIZE_4K as u64;
        let tail_off = (len % PAGE_SIZE_4K as u64) as usize;
        if tail_off != 0
            && let Some(folio) = state.entries.get(&tail_index).cloned()
        {
            let mut folio = folio.lock();
            folio.data()[tail_off..].fill(0);
            folio.mark_dirty();
            drop(folio);
            state.dirty_marks.insert(tail_index);
        }
    }

    /// Discards cached folio coverage for `[start, end)` without changing the
    /// owning inode's size, mirroring the cache half of Linux
    /// `truncate_pagecache_range()` used by hole punching.
    ///
    /// Folios fully covered by the range are dropped and their dirty state
    /// cleared, because the punch operation owns the data discard. Boundary
    /// folios keep their uncovered bytes; the covered span is zeroed and
    /// marked dirty so later writeback persists the zeros to the
    /// still-mapped boundary blocks.
    ///
    /// # Caller contract
    ///
    /// This is a raw container entry point: it neither invalidates
    /// registered user mappings nor takes the owning address space's
    /// `invalidate_lock` itself. The caller must hold that write lock for
    /// the whole call — concurrent writeback takes its read side and must
    /// not observe folios being dropped or re-dirtied mid-flight — and
    /// must invalidate views overlapping the range before and after the
    /// call. Frame safety does not depend on that notification: mapping
    /// runtimes pin the folios behind installed PTEs, so a dropped entry
    /// whose folio is still mapped stays allocated until the PTE is
    /// unmapped and flushed. The two invalidation passes instead narrow
    /// how long mappings may keep reading the pre-punch folio, converging
    /// each target mm at its next drain boundary. A
    /// private COW copy installed during that window is allowed to
    /// survive the punch: the mm-side anon object retains it and refaults
    /// restore it, as under Linux's `even_cows = 0` punch unmap.
    /// `AddressSpace::truncate_pagecache_range` (kvfs) is the safe entry
    /// point that establishes this contract; prefer it over calling this
    /// method directly.
    ///
    /// # Granularity
    ///
    /// All decisions are folio-granular: a folio is dropped only when it
    /// lies fully inside `[start, end)`, and boundary folios are zeroed
    /// over their covered byte span. A filesystem whose block size is
    /// smaller than the page size cannot express block-boundary punches
    /// inside a retained folio through this API; it must perform its own
    /// block-granularity zeroing of partial blocks (the role of ext4's
    /// buffer-head path) instead of relying on this container.
    pub fn punch_cached_folios(&self, start: u64, end: u64) {
        if end <= start {
            return;
        }
        let page_size = PAGE_SIZE_4K as u64;
        let start_index = start / page_size;
        let start_off = (start % page_size) as usize;
        let end_index = end / page_size;
        let end_off = (end % page_size) as usize;

        let mut state = self.state.lock();
        if start_index == end_index {
            zero_folio_span(&mut state, start_index, start_off, end_off);
            return;
        }

        if start_off != 0 {
            zero_folio_span(&mut state, start_index, start_off, PAGE_SIZE_4K);
        }
        let first_full = start_index + u64::from(start_off != 0);
        let mut batch = FolioBatch::new();
        loop {
            for (index, folio) in state
                .entries
                .range(first_full..end_index)
                .take(FolioBatch::CAPACITY)
            {
                batch.push(*index, folio.clone());
            }
            if batch.len() == 0 {
                break;
            }
            // The punch owns the data discard, so clear dirty before eviction
            // rather than requiring writeback.
            for (index, folio) in batch.iter() {
                folio.lock().clear_dirty();
                state.entries.remove(index);
                state.dirty_marks.remove(index);
            }
            batch.clear();
        }
        if end_off != 0 {
            zero_folio_span(&mut state, end_index, 0, end_off);
        }
    }

    /// Drops all cached folios during final mapping teardown.
    ///
    /// Unlike ordinary invalidation, final teardown may discard dirty folios
    /// because no later backing-store writeback is possible.
    pub fn truncate_final(&self) -> KResult<()> {
        Self::remove_folios_from(&mut self.state.lock(), 0);
        Ok(())
    }

    fn remove_folios_from(state: &mut MappingPagesState, first_index: PageIndex) {
        let mut batch = FolioBatch::new();
        loop {
            for (index, folio) in state
                .entries
                .range(first_index..)
                .take(FolioBatch::CAPACITY)
            {
                batch.push(*index, folio.clone());
            }
            if batch.len() == 0 {
                break;
            }
            // The state lock preserves identity throughout each removal. The
            // owner authorizes discarding data, so clear dirty before eviction.
            for (index, folio) in batch.iter() {
                folio.lock().clear_dirty();
                state.entries.remove(index);
                state.dirty_marks.remove(index);
            }
            batch.clear();
        }
        state.dirty_marks.retain(|index| *index < first_index);
    }

    fn zero_growth_tail(&self, state: &mut MappingPagesState, old_len: u64, new_len: u64) {
        if old_len == 0 {
            return;
        }
        let tail_index = (old_len - 1) / PAGE_SIZE_4K as u64;
        let Some(folio) = state.entries.get(&tail_index).cloned() else {
            return;
        };
        let page_start = tail_index * PAGE_SIZE_4K as u64;
        let old_off = (old_len - page_start) as usize;
        let new_off = (new_len - page_start).min(PAGE_SIZE_4K as u64) as usize;
        if old_off >= new_off {
            return;
        }
        let mut folio = folio.lock();
        folio.data()[old_off..new_off].fill(0);
        folio.mark_dirty();
        drop(folio);
        state.dirty_marks.insert(tail_index);
    }
}

/// Zeroes one cached folio span and records it as dirty.
///
/// Only boundary folios of a punch reach this path; uncovered bytes outside
/// `[span_start, span_end)` are left untouched.
fn zero_folio_span(
    state: &mut MappingPagesState,
    index: PageIndex,
    span_start: usize,
    span_end: usize,
) {
    if let Some(folio) = state.entries.get(&index).cloned() {
        let mut folio = folio.lock();
        folio.data()[span_start..span_end].fill(0);
        folio.mark_dirty();
        drop(folio);
        state.dirty_marks.insert(index);
    }
}
