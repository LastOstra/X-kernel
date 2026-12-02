// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use rs_fdtree::boot;

static DTB_DATA: &[u8] = include_bytes!("../dtb/test.dtb");

#[test]
fn boot_global_publishes_a_validated_tree() {
    // SAFETY: `DTB_DATA` is a static in-memory blob that outlives the test.
    unsafe { boot::init_from_ptr(DTB_DATA.as_ptr()) }.expect("valid test DTB");
    let tree = boot::fdt().expect("boot tree published");
    assert!(tree.all_nodes().next().is_some());
    assert_eq!(tree.total_size(), DTB_DATA.len());
}
