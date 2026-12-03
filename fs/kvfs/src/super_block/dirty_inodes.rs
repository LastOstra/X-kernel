// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Mount-local FIFO of regular inodes with dirty page-cache marks.

use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};

use intrusive_collections::{LinkedList, LinkedListAtomicLink, intrusive_adapter};
use pagecache::DirtyMappingObserver;

use crate::{Mutex, VfsInode, WeakVfsInode};

struct DirtyInode {
    link: LinkedListAtomicLink,
    inode: WeakVfsInode,
    queue: Weak<DirtyInodes>,
}

intrusive_adapter!(DirtyAdapter = Arc<DirtyInode>: DirtyInode { link => LinkedListAtomicLink });

impl DirtyMappingObserver for DirtyInode {
    fn set_dirty(self: Arc<Self>, dirty: bool) {
        let Some(queue) = self.queue.upgrade() else {
            return;
        };
        let mut entries = queue.entries.lock();
        if dirty {
            entries.push_back(self);
        } else {
            // SAFETY: self pins the node. The page index pairs this notification
            // with insertion in this FIFO, including on exclusive teardown.
            // Holding entries keeps the node linked here across lookup and removal.
            unsafe { entries.cursor_mut_from_ptr(Arc::as_ptr(&self)) }.remove();
        }
    }
}

pub(super) struct DirtyInodes {
    entries: Mutex<LinkedList<DirtyAdapter>>,
}

impl DirtyInodes {
    pub(super) fn new() -> Self {
        Self {
            entries: Mutex::new(LinkedList::new(DirtyAdapter::new())),
        }
    }

    pub(super) fn track(self: &Arc<Self>, inode: &Arc<VfsInode>) {
        inode
            .address_space()
            .track_dirty_pages(Arc::new(DirtyInode {
                link: LinkedListAtomicLink::new(),
                inode: Arc::downgrade(inode),
                queue: Arc::downgrade(self),
            }));
    }

    /// Rotate only linked identities. Upgrade outside the queue lock so final
    /// inode eviction can never run under the lock used by page-index callbacks.
    pub(super) fn batch(&self, limit: usize) -> (Vec<WeakVfsInode>, bool) {
        let mut entries = self.entries.lock();
        let mut iter = entries.iter();
        let batch: Vec<_> = iter
            .by_ref()
            .take(limit)
            .map(|node| node.inode.clone())
            .collect();
        let more = iter.next().is_some();
        if more {
            for _ in &batch {
                let head = entries.pop_front().expect("selected inode is linked");
                entries.push_back(head);
            }
        }
        (batch, more)
    }
}
