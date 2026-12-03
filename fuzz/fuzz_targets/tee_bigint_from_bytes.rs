// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if data.is_empty() {
        return;
    }
    let sign = if data[0] & 1 == 0 { 1 } else { -1 };
    let _ = tee_crypto::bignum::TeeBigInt::from_sign_bytes(sign, &data[1..]);
    if let Ok(n) = tee_crypto::bignum::TeeBigInt::from_sign_bytes(sign, &data[1..]) {
        let _ = n.bit_length();
        let _ = n.is_zero();
        let _ = n.is_negative();
    }
});
