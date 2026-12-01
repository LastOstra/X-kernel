// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! `MEM_SYNC` direction semantics, against a target that records the calls.

use core::cell::Cell;

use kvfs::VfsResult;
use memaddr::PAGE_SIZE_4K;
use unittest::{assert, assert_eq, def_test};

use super::{SyncTarget, sync_target};

/// Records which cache-maintenance hook `sync_target` reached.
struct Recording {
    cleans: Cell<usize>,
    invalidates: Cell<usize>,
}

impl Recording {
    const fn new() -> Self {
        Self {
            cleans: Cell::new(0),
            invalidates: Cell::new(0),
        }
    }
}

impl SyncTarget for Recording {
    fn len_bytes(&self) -> usize {
        PAGE_SIZE_4K
    }

    fn clean(&self) -> VfsResult<()> {
        self.cleans.set(self.cleans.get() + 1);
        Ok(())
    }

    fn invalidate(&self) -> VfsResult<()> {
        self.invalidates.set(self.invalidates.get() + 1);
        Ok(())
    }
}

/// A combined request is both a clean and an invalidate, like Linux's
/// `rknpu_gem_sync_ioctl`; the old code folded this to clean only.
#[def_test]
fn both_directions_clean_and_invalidate() {
    let recording = Recording::new();
    assert!(sync_target(&recording, 0, PAGE_SIZE_4K as u64, true, true).is_ok());
    assert_eq!(recording.cleans.get(), 1);
    assert_eq!(recording.invalidates.get(), 1);
}

#[def_test]
fn to_device_only_cleans() {
    let recording = Recording::new();
    assert!(sync_target(&recording, 0, PAGE_SIZE_4K as u64, true, false).is_ok());
    assert_eq!(recording.cleans.get(), 1);
    assert_eq!(recording.invalidates.get(), 0);
}

#[def_test]
fn from_device_only_invalidates() {
    let recording = Recording::new();
    assert!(sync_target(&recording, 0, PAGE_SIZE_4K as u64, false, true).is_ok());
    assert_eq!(recording.cleans.get(), 0);
    assert_eq!(recording.invalidates.get(), 1);
}

#[def_test]
fn no_direction_is_a_no_op() {
    let recording = Recording::new();
    assert!(sync_target(&recording, 0, PAGE_SIZE_4K as u64, false, false).is_ok());
    assert_eq!(recording.cleans.get(), 0);
    assert_eq!(recording.invalidates.get(), 0);
}

#[def_test]
fn out_of_range_is_refused_before_any_hook() {
    let recording = Recording::new();
    assert!(sync_target(&recording, 0, PAGE_SIZE_4K as u64 + 1, true, true).is_err());
    assert_eq!(recording.cleans.get(), 0);
    assert_eq!(recording.invalidates.get(), 0);
}
