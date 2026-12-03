// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(path) = core::str::from_utf8(data) else {
        return;
    };
    // Production `P9Fid::walk` validates the VFS-split component list via
    // `validate_names` (length cap + per-component `validate_name`).
    let names: Vec<&str> = path.split('/').collect();
    let _ = fs9p::fuzz::validate_names(&names);
});
