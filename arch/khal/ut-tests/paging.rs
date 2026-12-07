// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use kalloc::{UsageKind, alloc_compound_pages_ref, alloc_page_ref, user_mapping_count};
use memaddr::PAGE_SIZE_4K;
use unittest::def_test;

use super::{MappingFlags, PageSize, PageTable};

#[def_test]
fn test_mapping_flags_combine() {
    let flags = MappingFlags::READ | MappingFlags::WRITE;
    assert!(flags.contains(MappingFlags::READ));
    assert!(flags.contains(MappingFlags::WRITE));
}

#[def_test]
fn test_mapping_flags_empty() {
    let flags = MappingFlags::empty();
    assert!(flags.is_empty());
}

#[def_test]
fn user_mapcount_tracks_managed_aliases_replacement_and_sparse_removal() {
    let old = alloc_page_ref(UsageKind::VirtMem).unwrap();
    let replacement = alloc_page_ref(UsageKind::VirtMem).unwrap();
    let old_paddr = old.phys_addr();
    let new_paddr = replacement.phys_addr();
    let start = 0x400000usize;
    let base = start.into();
    let alias = (start + 2 * PAGE_SIZE_4K).into();
    let flags = MappingFlags::USER | MappingFlags::READ;
    let mut table = PageTable::try_new().unwrap();
    let mut edit = table.modify();

    assert_eq!(user_mapping_count(old_paddr), Some(0));
    edit.map(base, old.try_clone_ref().unwrap(), flags).unwrap();
    assert_eq!(user_mapping_count(old_paddr), Some(1));
    edit.map_existing(base, alias).unwrap();
    assert_eq!(user_mapping_count(old_paddr), Some(2));

    let expected = edit.query_entry(base).unwrap();
    edit.replace_if_same(base, expected, replacement, flags)
        .unwrap();
    assert_eq!(user_mapping_count(old_paddr), Some(1));
    assert_eq!(user_mapping_count(new_paddr), Some(1));
    assert!(
        edit.replace_if_same(base, expected, old.try_clone_ref().unwrap(), flags)
            .is_err()
    );
    assert_eq!(user_mapping_count(old_paddr), Some(1));
    assert_eq!(user_mapping_count(new_paddr), Some(1));

    edit.protect(alias, flags | MappingFlags::WRITE).unwrap();
    assert_eq!(user_mapping_count(old_paddr), Some(1));
    edit.protect(alias, MappingFlags::empty()).unwrap();
    assert_eq!(user_mapping_count(old_paddr), Some(0));
    edit.unmap_sparse_region(base, 3 * PAGE_SIZE_4K, PageSize::Size4K)
        .unwrap();
    assert_eq!(user_mapping_count(new_paddr), Some(0));
    edit.finish();
}

#[def_test]
fn user_mapcount_tracks_raw_remap_unmap_and_excludes_kernel_aliases() {
    let first = alloc_page_ref(UsageKind::VirtMem).unwrap();
    let second = alloc_page_ref(UsageKind::VirtMem).unwrap();
    let first_paddr = first.phys_addr();
    let second_paddr = second.phys_addr();
    let start = 0x600000usize;
    let base = start.into();
    let alias = (start + PAGE_SIZE_4K).into();
    let flags = MappingFlags::USER | MappingFlags::READ;
    let mut kernel_table = PageTable::try_new_kernel().unwrap();
    kernel_table
        .modify()
        .map_raw(base, first_paddr, PageSize::Size4K, flags)
        .unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(0));

    let mut user_table = PageTable::try_new().unwrap();
    let mut edit = user_table.modify();
    edit.map_raw(base, first_paddr, PageSize::Size4K, MappingFlags::READ)
        .unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(0));
    edit.protect(base, flags).unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(1));

    let expected = edit.query_entry(base).unwrap();
    edit.replace_if_same_raw(base, expected, second_paddr, flags)
        .unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(0));
    assert_eq!(user_mapping_count(second_paddr), Some(1));
    edit.remap_raw(base, first_paddr, flags).unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(1));
    assert_eq!(user_mapping_count(second_paddr), Some(0));

    edit.map_raw(alias, first_paddr, PageSize::Size4K, flags)
        .unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(2));
    edit.unmap(base).unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(1));
    edit.unmap(alias).unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(0));

    edit.map_raw(base, first_paddr, PageSize::Size4K, flags)
        .unwrap();
    assert_eq!(user_mapping_count(first_paddr), Some(1));
    edit.finish();
    drop(edit);

    // Neither table was ever activated. The raw backing still owns both pages.
    drop(user_table);
    drop(kernel_table);
    assert_eq!(user_mapping_count(first_paddr), Some(0));
}

#[cfg(any(
    target_arch = "aarch64",
    target_arch = "loongarch64",
    target_arch = "x86_64"
))]
#[def_test]
fn user_mapcount_excludes_device_and_uncached_aliases() {
    let page = alloc_page_ref(UsageKind::VirtMem).unwrap();
    let paddr = page.phys_addr();
    let base = 0x800000usize.into();
    let flags = MappingFlags::USER | MappingFlags::READ;
    let mut table = PageTable::try_new().unwrap();
    let mut edit = table.modify();

    edit.map_raw(base, paddr, PageSize::Size4K, flags | MappingFlags::DEVICE)
        .unwrap();
    assert_eq!(user_mapping_count(paddr), Some(0));
    edit.protect(base, flags).unwrap();
    assert_eq!(user_mapping_count(paddr), Some(1));
    edit.protect(base, flags | MappingFlags::UNCACHED).unwrap();
    assert_eq!(user_mapping_count(paddr), Some(0));
    edit.unmap(base).unwrap();
    edit.finish();
}

#[def_test(serial)]
fn user_mapcount_covers_each_huge_leaf_frame_and_retires_it_on_drop() {
    let size = PageSize::Size2M;
    let bytes = size as usize;
    let page = alloc_compound_pages_ref(bytes / PAGE_SIZE_4K, bytes, UsageKind::VirtMem).unwrap();
    let paddr = page.phys_addr();
    let mut table = PageTable::try_new().unwrap();
    let flags = MappingFlags::USER | MappingFlags::READ;
    let start = 0x1000000usize;
    let base = start.into();
    let alias = (start + bytes).into();
    let middle = paddr + (bytes / 2);
    let end = paddr + (bytes - PAGE_SIZE_4K);
    let mut edit = table.modify();

    edit.map_sized(base, page.try_clone_ref().unwrap(), size, flags)
        .unwrap();
    assert_eq!(user_mapping_count(paddr), Some(1));
    assert_eq!(user_mapping_count(middle), Some(1));
    assert_eq!(user_mapping_count(end), Some(1));

    // Partial sparse removal is rejected before changing the huge leaf.
    assert_eq!(
        edit.unmap_sparse_region(base, PAGE_SIZE_4K, PageSize::Size4K),
        Err(page_table::PtError::MappedToHugePage)
    );
    edit.map_raw(alias, middle, PageSize::Size4K, flags)
        .unwrap();
    assert_eq!(user_mapping_count(middle), Some(2));
    edit.finish();
    drop(edit);
    drop(table);
    assert_eq!(user_mapping_count(paddr), Some(0));
    assert_eq!(user_mapping_count(middle), Some(0));
    assert_eq!(user_mapping_count(end), Some(0));
}
