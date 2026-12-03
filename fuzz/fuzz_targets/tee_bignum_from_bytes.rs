// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = tee_crypto::bignum::TeeBigNum::from_bytes(data);
    if let Ok(n) = tee_crypto::bignum::TeeBigNum::from_bytes(data) {
        let _ = n.to_bytes();
        let _ = n.bit_length();
    }
});
