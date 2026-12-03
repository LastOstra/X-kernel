// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = kernel_image_metadata::decode_build_info(data);

    // Also try common truncations / padded descriptors the encoder reserves.
    if data.len() >= 4 {
        let _ = kernel_image_metadata::decode_build_info(&data[..data.len() / 2]);
    }
    if !data.is_empty() && data.len() < kernel_image_metadata::BUILD_INFO_DESCRIPTOR_SIZE {
        let mut padded = [0u8; kernel_image_metadata::BUILD_INFO_DESCRIPTOR_SIZE];
        padded[..data.len()].copy_from_slice(data);
        let _ = kernel_image_metadata::decode_build_info(&padded);
    }
});
