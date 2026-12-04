// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Byte-cookie layouts shared by streams that started before the same HTree split.

use alloc::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::mem;

use crate::sync::Mutex;

/// Splits append the new leaf and rewrite the original leaf in place. A stream
/// can keep its byte cookies by ignoring appended blocks and using the first
/// pre-split image of each original block that moved entries.
pub(crate) struct DirectoryLayout {
    pub(super) size: u64,
    blocks: Mutex<BTreeMap<u64, Arc<[u8]>>>,
}

impl DirectoryLayout {
    pub(super) fn original_block(&self, block_start: u64) -> Option<Arc<[u8]>> {
        self.blocks.lock().get(&block_start).cloned()
    }
}

/// The resident inode keeps only weak references. Readers own the block images.
#[derive(Default)]
pub(crate) struct DirectoryLayouts {
    current: Weak<DirectoryLayout>,
    older: Vec<Weak<DirectoryLayout>>,
}

impl DirectoryLayouts {
    pub(crate) fn current(&mut self, size: u64) -> Arc<DirectoryLayout> {
        if let Some(layout) = self.current.upgrade() {
            return layout;
        }
        let layout = Arc::new(DirectoryLayout {
            size,
            blocks: Mutex::new(BTreeMap::new()),
        });
        self.current = Arc::downgrade(&layout);
        layout
    }

    /// Called under mount write exclusion before publishing a repacked block.
    pub(crate) fn preserve(&mut self, block_start: u64, original: &[u8]) {
        if self.current.strong_count() != 0 {
            self.older.push(mem::take(&mut self.current));
        }
        let mut image = None;
        self.older.retain(|reader| {
            let Some(layout) = reader.upgrade() else {
                return false;
            };
            if block_start < layout.size {
                layout.blocks.lock().entry(block_start).or_insert_with(|| {
                    Arc::clone(image.get_or_insert_with(|| Arc::from(original)))
                });
            }
            true
        });
    }
}
