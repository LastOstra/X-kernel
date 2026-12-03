// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut off = 0usize;
    while off < data.len() {
        if fs9p::fuzz::read_u8(data, &mut off).is_err() {
            break;
        }
        if fs9p::fuzz::read_u16(data, &mut off).is_err() {
            break;
        }
        if fs9p::fuzz::read_u32(data, &mut off).is_err() {
            break;
        }
        if fs9p::fuzz::read_u64(data, &mut off).is_err() {
            break;
        }
        if fs9p::fuzz::read_str(data, &mut off).is_err() {
            break;
        }
        if fs9p::fuzz::read_qid(data, &mut off).is_err() {
            break;
        }
    }

    // Also exercise from a fresh offset with only qid/str paths.
    let mut off2 = 0usize;
    let _ = fs9p::fuzz::read_qid(data, &mut off2);
    let mut off3 = 0usize;
    let _ = fs9p::fuzz::read_str(data, &mut off3);

    // Mid-buffer starts hit misaligned / short-tail branches.
    if data.len() > 4 {
        let mut mid = data.len() / 3;
        let _ = fs9p::fuzz::read_qid(data, &mut mid);
        let mut mid = data.len() / 2;
        let _ = fs9p::fuzz::read_str(data, &mut mid);
    }
});
