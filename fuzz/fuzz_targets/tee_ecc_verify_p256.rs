// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;
use tee_crypto::asymmetric::EccCurve;
use tee_crypto::hash::{DigestBytes, HashAlgorithm};
use tee_crypto::material::{SignatureAlgorithm, SignatureBytes, SignatureEncoding};
use tee_crypto::tee_ops::ecc::{EccHashAlgo, ecc_public_from_private_bytes, ecc_verify};

fuzz_target!(|data: &[u8]| {
    // Layout: secret[32] || digest[32] || signature[...]
    // Derive P = d·G from the secret so `public_from_xy` succeeds and the
    // harness reaches signature parsing / verify_prehashed. Encoding is
    // selected by secret[0] LSB so dedicated DER/raw seeds stay distinct.
    if data.len() < 64 {
        return;
    }
    let secret = &data[..32];
    let Ok(public) = ecc_public_from_private_bytes(EccCurve::P256, secret) else {
        return;
    };
    let digest = DigestBytes::new(data[32..64].to_vec(), HashAlgorithm::Sha256);
    let signature = SignatureBytes::new(
        data[64..].to_vec(),
        SignatureAlgorithm::Ecdsa(EccCurve::P256),
        if secret[0] & 1 == 0 {
            SignatureEncoding::Der
        } else {
            SignatureEncoding::Raw
        },
    );
    let _ = ecc_verify(
        EccCurve::P256,
        EccHashAlgo::Sha256,
        public.public_x.as_bytes(),
        public.public_y.as_bytes(),
        &digest,
        &signature,
    );
});
