// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Same decoder `P9Fid::read_dir` uses, including the name-length and
    // slash/NUL checks. Prefix slices reach the short-buffer exit.
    let _ = fs9p::fuzz::parse_dir_entries_l(data);
    if data.len() > 8 {
        let _ = fs9p::fuzz::parse_dir_entries_l(&data[..data.len() / 2]);
    }
});
