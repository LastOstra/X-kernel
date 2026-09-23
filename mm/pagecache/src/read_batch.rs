// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Bounded resident references for buffered reads.

use alloc::sync::Arc;

use ksync::Mutex;

use crate::{Folio, MappingPages, PageIndex};

/// A contiguous prefix of resident folio references, collected under one mapping lock.
///
/// References preserve allocation lifetime, not residency. Each access takes the
/// folio lock and checks invalidation before exposing immutable bytes. No mapping
/// lock is held during the callback. Dropping a batch only releases references.
pub struct ReadFolioBatch {
    start: PageIndex,
    entries: [Option<Arc<Mutex<Folio>>>; Self::CAPACITY],
    len: usize,
}

impl ReadFolioBatch {
    /// Maximum references retained by one buffered-read batch (128 KiB).
    pub const CAPACITY: usize = 32;

    /// Returns the number of contiguous references collected.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns whether no resident prefix was found.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads immutable bytes while holding the selected folio's content lock.
    ///
    /// Returns `None` without invoking `read` if the index was not collected or
    /// the entry was invalidated. The caller must resolve that index again.
    /// Invalidation and this check share the folio lock: removal either precedes
    /// the check or waits until the callback has completed. Callbacks obey the
    /// same folio-lock restrictions as ordinary buffered reads.
    pub fn with_folio<R>(&self, index: PageIndex, read: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let slot = usize::try_from(index.checked_sub(self.start)?).ok()?;
        let folio = self.entries.get(slot)?.as_ref()?;
        let mut folio = folio.lock();
        if folio.is_invalidated() {
            return None;
        }
        Some(read(folio.data()))
    }
}

impl MappingPages {
    /// Collects up to `count` resident, contiguous folios starting at `start`.
    ///
    /// Stops at the first hole or [`ReadFolioBatch::CAPACITY`], without allocating
    /// or materializing missing pages. Only index traversal and reference
    /// acquisition hold the mapping lock; callers copy after it is released.
    pub fn read_batch(&self, start: PageIndex, count: usize) -> ReadFolioBatch {
        let mut batch = ReadFolioBatch {
            start,
            entries: core::array::from_fn(|_| None),
            len: 0,
        };
        let count = count.min(ReadFolioBatch::CAPACITY);
        if count == 0 {
            return batch;
        }
        let state = self.state.lock();
        for (&index, folio) in state.entries.range(start..).take(count) {
            if start.checked_add(batch.len as u64) != Some(index) {
                break;
            }
            batch.entries[batch.len] = Some(folio.clone());
            batch.len += 1;
        }
        batch
    }
}
