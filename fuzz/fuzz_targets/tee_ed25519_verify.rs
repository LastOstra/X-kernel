// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Layout: pk[32] || sig[64] || message[...]
    if data.len() < 96 {
        return;
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&data[..32]);
    let sig = &data[32..96];
    let msg = &data[96..];
    let _ = tee_crypto::ed25519::ed25519_verify(&pk, msg, sig);
});
