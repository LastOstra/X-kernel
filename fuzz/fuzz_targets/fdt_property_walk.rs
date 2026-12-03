// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(fdt) = rs_fdtree::LinuxFdt::new(data) else {
        return;
    };

    // Bounded full-tree property walk — distinct from typed helper entrypoints.
    for (i, node) in fdt.all_nodes().enumerate() {
        if i >= 512 {
            break;
        }
        let _ = node.name;
        let _ = node.compatible();
        for (j, prop) in node.properties().enumerate() {
            if j >= 64 {
                break;
            }
            let _ = prop.name;
            let _ = prop.value.len();
            let _ = core::str::from_utf8(prop.value);
        }
    }
});
