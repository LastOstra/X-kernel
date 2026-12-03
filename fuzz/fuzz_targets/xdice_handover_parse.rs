// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = xdice::dice_parse_handover(data);

    // Prefix / truncated handover maps hit early-exit length branches.
    if data.len() > 8 {
        let _ = xdice::dice_parse_handover(&data[..data.len() / 2]);
        let _ = xdice::dice_parse_handover(&data[..8.min(data.len())]);
    }
});
