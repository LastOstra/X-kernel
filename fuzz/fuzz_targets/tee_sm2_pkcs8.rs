// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = tee_crypto::sm2::sm2_secret_scalar_from_pkcs8_der(data);
    // Truncations / mid slices help DER length / OID mismatch paths.
    if data.len() >= 8 {
        let _ = tee_crypto::sm2::sm2_secret_scalar_from_pkcs8_der(&data[..data.len() / 2]);
    }
    if data.len() >= 4 {
        let _ = tee_crypto::sm2::sm2_secret_scalar_from_pkcs8_der(&data[data.len() / 4..]);
    }
});
