// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = tee_crypto::sm2::sm2_validate_sec1_public_key(data);
    if data.len() >= 65 {
        let _ = tee_crypto::sm2::sm2_validate_sec1_public_key(&data[..65]);
    }
    if data.len() >= 33 {
        // Compressed / truncated prefixes commonly appear in mutation.
        let _ = tee_crypto::sm2::sm2_validate_sec1_public_key(&data[..33]);
    }
});
