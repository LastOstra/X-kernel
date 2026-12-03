// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Layout: sec1_pubkey[65] || signature[64] || message[...]
    // Also try shorter SEC1 prefixes when input is small.
    if data.len() < 65 + 64 {
        if !data.is_empty() {
            let _ = tee_crypto::sm2::sm2_verify_message_sec1(data, b"", b"");
        }
        return;
    }
    let pk = &data[..65];
    let sig = &data[65..129];
    let msg = &data[129..];
    let _ = tee_crypto::sm2::sm2_verify_message_sec1(pk, msg, sig);
});
