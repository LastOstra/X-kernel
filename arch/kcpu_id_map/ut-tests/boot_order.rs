#![cfg(not(target_arch = "x86_64"))]

// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert, def_test};

static DTB_DATA: &[u8] = include_bytes!("../../../drivers/firmware/rs-fdtree/dtb/test.dtb");

#[def_test]
fn early_cpu_map_bootstrap_does_not_touch_the_boot_global() {
    crate::arch::bootstrap_from_ptr_for_test(DTB_DATA.as_ptr());

    // A regression that reaches runtime_fdt() in the early path sets the
    // test-visible flag; the assertion then fails without relying on a panic.
    assert!(!crate::cpu_id::early_boot_queried());
    assert!(crate::is_initialized());
}
