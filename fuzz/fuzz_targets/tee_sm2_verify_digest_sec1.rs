// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Layout: sec1_pubkey[65] || digest[32] || signature_der[...]
    if data.len() < 65 + 32 {
        return;
    }
    let pk = &data[..65];
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&data[65..97]);
    let sig = &data[97..];
    let _ = tee_crypto::sm2::sm2_verify_digest_sec1(pk, &digest, sig);
});
