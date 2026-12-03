// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Layout: pk[32] || sig[64] || flags[1] || ctx_len[1] || ctx[ctx_len] || message[...]
    if data.len() < 98 {
        return;
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&data[..32]);
    let sig = &data[32..96];
    let flags = data[96];
    let ctx_len = data[97] as usize;
    let rest = &data[98..];
    if rest.len() < ctx_len {
        return;
    }
    let ctx = rest[..ctx_len].to_vec();
    let msg = &rest[ctx_len..];

    let variant = tee_crypto::ed25519::Ed25519Variant {
        prehash: (flags & 1) != 0,
        context: if ctx.is_empty() { None } else { Some(ctx) },
    };
    let _ = variant.validate();
    let _ = tee_crypto::ed25519::ed25519_verify_variant(&pk, msg, sig, &variant);
});
