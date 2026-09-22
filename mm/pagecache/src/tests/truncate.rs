// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Resize and final teardown tests.

use alloc::vec;

use memaddr::PAGE_SIZE_4K;
use unittest::{assert_eq, def_test};

use super::{dirty_indices, new_cache, write_cached};
use crate::PageCacheKind;

#[def_test]
fn shrink_drops_full_folios_and_zeros_surviving_tail() {
    let cache = new_cache(PageCacheKind::InMemory);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K * 2]).unwrap();

    let new_len = (PAGE_SIZE_4K / 2) as u64;
    cache.resize_cached_folios((PAGE_SIZE_4K * 2) as u64, new_len);

    assert_eq!(cache.nrpages(), 1);
    assert_eq!(dirty_indices(&cache), vec![0]);
    let tail_is_zero = cache.with_folio(0, |folio| {
        let folio = folio.expect("surviving folio");
        let tail_is_zero = folio.data()[PAGE_SIZE_4K / 2..]
            .iter()
            .all(|byte| *byte == 0);
        folio.clear_dirty();
        tail_is_zero
    });
    assert!(tail_is_zero);
    assert!(dirty_indices(&cache).is_empty());
}

#[def_test]
fn growth_zeros_cached_tail_and_marks_it_dirty() {
    let cache = new_cache(PageCacheKind::FileBacked);
    cache
        .filemap_add_folio(0, 0, &vec![0x5a; PAGE_SIZE_4K])
        .unwrap();
    let old_len = (PAGE_SIZE_4K / 4) as u64;
    let new_len = (PAGE_SIZE_4K / 2) as u64;
    assert!(dirty_indices(&cache).is_empty());

    cache.resize_cached_folios(old_len, new_len);

    assert_eq!(dirty_indices(&cache), vec![0]);
    let (is_dirty, growth_range_is_zero) = cache.with_folio(0, |folio| {
        let folio = folio.expect("grown tail folio");
        let state = (
            folio.is_dirty(),
            folio.data()[old_len as usize..new_len as usize]
                .iter()
                .all(|byte| *byte == 0),
        );
        folio.clear_dirty();
        state
    });
    assert!(is_dirty);
    assert!(growth_range_is_zero);
    assert!(dirty_indices(&cache).is_empty());
}
#[def_test]
fn final_truncate_discards_dirty_folios() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, b"dirty").unwrap();

    cache.truncate_final().unwrap();
    assert_eq!(cache.nrpages(), 0);
    assert!(dirty_indices(&cache).is_empty());
}

#[def_test]
fn shrink_and_final_teardown_remove_multiple_sparse_batches() {
    let cache = new_cache(PageCacheKind::FileBacked);
    let count = crate::FolioBatch::CAPACITY * 3 + 2;
    for index in 0..count {
        write_cached(&cache, (index * 2 * PAGE_SIZE_4K) as u64, b"dirty").unwrap();
    }
    // Teardown uses page indices directly and must handle the maximum index
    // without wrapping a traversal cursor back to zero.
    cache.filemap_add_folio(u64::MAX, 0, b"last").unwrap();
    let retained = cache.state.lock().entries[&((count - 1) as u64 * 2)].clone();
    let new_len = (crate::FolioBatch::CAPACITY * 2 * PAGE_SIZE_4K + 1) as u64;
    cache.resize_cached_folios((count * 2 * PAGE_SIZE_4K) as u64, new_len);
    assert_eq!(cache.nrpages(), (crate::FolioBatch::CAPACITY + 1) as u64);
    assert!(!retained.lock().is_dirty());
    cache.with_folio((crate::FolioBatch::CAPACITY * 2) as u64, |folio| {
        assert!(folio.unwrap().data()[1..].iter().all(|byte| *byte == 0));
    });
    cache.truncate_final().unwrap();
    assert_eq!(cache.nrpages(), 0);
    assert!(dirty_indices(&cache).is_empty());
}

#[def_test]
fn punch_drops_full_folios_and_clears_dirty() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K * 3]).unwrap();
    assert_eq!(dirty_indices(&cache), vec![0, 1, 2]);

    cache.punch_cached_folios(PAGE_SIZE_4K as u64, (PAGE_SIZE_4K * 2) as u64);

    assert_eq!(cache.nrpages(), 2);
    assert_eq!(dirty_indices(&cache), vec![0, 2]);
    for index in [0, 2] {
        let unchanged = cache.with_folio(index, |folio| {
            let folio = folio.expect("boundary folio survives");
            folio.is_dirty() && folio.data().iter().all(|byte| *byte == 0x5a)
        });
        assert!(unchanged);
    }
}

#[def_test]
fn punch_zeroes_boundary_folio_spans() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K * 3]).unwrap();

    let start = (PAGE_SIZE_4K / 2) as u64;
    let end = ((PAGE_SIZE_4K * 5) / 2) as u64;
    cache.punch_cached_folios(start, end);

    assert_eq!(cache.nrpages(), 2);
    assert_eq!(dirty_indices(&cache), vec![0, 2]);
    let head = cache.with_folio(0, |folio| {
        let folio = folio.expect("head boundary folio survives");
        (
            folio.data()[..PAGE_SIZE_4K / 2]
                .iter()
                .all(|byte| *byte == 0x5a),
            folio.data()[PAGE_SIZE_4K / 2..]
                .iter()
                .all(|byte| *byte == 0),
        )
    });
    assert!(head.0, "uncovered head bytes must survive");
    assert!(head.1, "covered head span must be zeroed");
    let tail = cache.with_folio(2, |folio| {
        let folio = folio.expect("tail boundary folio survives");
        (
            folio.data()[..PAGE_SIZE_4K / 2]
                .iter()
                .all(|byte| *byte == 0),
            folio.data()[PAGE_SIZE_4K / 2..]
                .iter()
                .all(|byte| *byte == 0x5a),
        )
    });
    assert!(tail.0, "covered tail span must be zeroed");
    assert!(tail.1, "uncovered tail bytes must survive");
}

#[def_test]
fn punch_within_single_folio_zeroes_only_covered_span() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K]).unwrap();

    let start = (PAGE_SIZE_4K / 4) as u64;
    let end = (PAGE_SIZE_4K / 2) as u64;
    cache.punch_cached_folios(start, end);

    assert_eq!(cache.nrpages(), 1);
    assert_eq!(dirty_indices(&cache), vec![0]);
    let spans = cache.with_folio(0, |folio| {
        let folio = folio.expect("single folio survives");
        (
            folio.data()[..PAGE_SIZE_4K / 4]
                .iter()
                .all(|byte| *byte == 0x5a),
            folio.data()[PAGE_SIZE_4K / 4..PAGE_SIZE_4K / 2]
                .iter()
                .all(|byte| *byte == 0),
            folio.data()[PAGE_SIZE_4K / 2..]
                .iter()
                .all(|byte| *byte == 0x5a),
        )
    });
    assert!(spans.0);
    assert!(spans.1);
    assert!(spans.2);
}

#[def_test]
fn punch_aligned_range_touches_no_boundary() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K * 4]).unwrap();

    cache.punch_cached_folios(PAGE_SIZE_4K as u64, (PAGE_SIZE_4K * 3) as u64);

    assert_eq!(cache.nrpages(), 2);
    assert_eq!(dirty_indices(&cache), vec![0, 3]);
    let boundaries_unchanged = cache.with_folio(0, |folio| {
        folio
            .expect("head folio survives")
            .data()
            .iter()
            .all(|byte| *byte == 0x5a)
    }) && cache.with_folio(3, |folio| {
        folio
            .expect("tail folio survives")
            .data()
            .iter()
            .all(|byte| *byte == 0x5a)
    });
    assert!(boundaries_unchanged);
}

#[def_test]
fn punch_beyond_cached_tail_is_noop() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K]).unwrap();

    cache.punch_cached_folios((PAGE_SIZE_4K * 3) as u64, (PAGE_SIZE_4K * 5) as u64);

    assert_eq!(cache.nrpages(), 1);
    assert_eq!(dirty_indices(&cache), vec![0]);
}

#[def_test]
fn punch_empty_range_is_noop() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K * 2]).unwrap();

    cache.punch_cached_folios((PAGE_SIZE_4K) as u64, (PAGE_SIZE_4K) as u64);

    assert_eq!(cache.nrpages(), 2);
    assert_eq!(dirty_indices(&cache), vec![0, 1]);
}

#[def_test]
fn punch_boundary_zeros_persist_through_writeback() {
    let cache = new_cache(PageCacheKind::FileBacked);
    write_cached(&cache, 0, &vec![0x5a; PAGE_SIZE_4K * 3]).unwrap();
    cache.punch_cached_folios((PAGE_SIZE_4K / 2) as u64, ((PAGE_SIZE_4K * 5) / 2) as u64);

    let mut writes = vec![];
    let mut nr_to_write = usize::MAX;
    let mut pages_skipped = 0;
    cache
        .writeback_until(
            (PAGE_SIZE_4K * 3) as u64,
            0..u64::MAX,
            &mut nr_to_write,
            &mut pages_skipped,
            &mut |index, data, valid_len| {
                writes.push((index, valid_len, data.to_vec()));
                Ok(())
            },
        )
        .unwrap();

    // The dropped interior folio is never submitted; the surviving boundary
    // folios persist their zeroed covered spans to the backing store.
    assert_eq!(writes.len(), 2);
    let (head_index, head_len, head) = &writes[0];
    let (tail_index, tail_len, tail) = &writes[1];
    assert_eq!((*head_index, *tail_index), (0, 2));
    assert_eq!((*head_len, *tail_len), (PAGE_SIZE_4K, PAGE_SIZE_4K));
    assert!(head[..PAGE_SIZE_4K / 2].iter().all(|byte| *byte == 0x5a));
    assert!(head[PAGE_SIZE_4K / 2..].iter().all(|byte| *byte == 0));
    assert!(tail[..PAGE_SIZE_4K / 2].iter().all(|byte| *byte == 0));
    assert!(tail[PAGE_SIZE_4K / 2..].iter().all(|byte| *byte == 0x5a));
    assert!(dirty_indices(&cache).is_empty());
}
