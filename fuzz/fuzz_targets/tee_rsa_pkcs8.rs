// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = tee_crypto::tee_ops::rsa::rsa_private_key_from_pkcs8_der(data);
    let _ = tee_crypto::tee_ops::rsa::rsa_key_components_from_pkcs8_der(data);
    if data.len() > 16 {
        let half = &data[..data.len() / 2];
        let _ = tee_crypto::tee_ops::rsa::rsa_private_key_from_pkcs8_der(half);
        let _ = tee_crypto::tee_ops::rsa::rsa_key_components_from_pkcs8_der(half);
    }
});
