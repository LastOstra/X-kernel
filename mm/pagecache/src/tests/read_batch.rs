// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Resident batches preserve read identity across removal and replacement.

use unittest::def_test;

use super::*;

#[def_test]
fn read_batch_rejects_removed_reference_after_same_index_replacement() {
    let cache = new_cache(PageCacheKind::InMemory);
    write_cached(&cache, 0, &[0x11]).unwrap();
    let batch = cache.read_batch(0, 1);
    assert_eq!(batch.with_folio(0, |bytes| bytes[0]), Some(0x11));
    cache.resize_cached_folios(PAGE_SIZE_4K as u64, 0);
    write_cached(&cache, 0, &[0x22]).unwrap();
    assert_eq!(batch.with_folio(0, |bytes| bytes[0]), None);
    assert_eq!(
        cache.read_batch(0, 1).with_folio(0, |bytes| bytes[0]),
        Some(0x22)
    );
}

#[def_test]
fn read_batch_stops_at_holes_and_preserves_dirty_state() {
    let cache = new_cache(PageCacheKind::InMemory);
    write_cached(&cache, 0, &[0x33]).unwrap();
    write_cached(&cache, (PAGE_SIZE_4K * 2) as u64, &[0x44]).unwrap();
    let batch = cache.read_batch(0, 3);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch.with_folio(0, |bytes| bytes[0]), Some(0x33));
    assert_eq!(batch.with_folio(1, |_| ()), None);
    assert_eq!(dirty_indices(&cache), [0, 2]);
    cache.truncate_final().unwrap();
    assert_eq!(batch.with_folio(0, |_| ()), None);
}
