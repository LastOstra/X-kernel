// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut input = xdice::cbor_reader::CborIn::new(data);
    for _ in 0..64 {
        if input.is_at_end() {
            break;
        }
        if input.read_skip().is_err() {
            break;
        }
    }

    // Typed readers from a fresh cursor — hit more decode branches than skip alone.
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.peek_initial_value_and_argument();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_uint();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_int();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_bstr();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_tstr();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_array();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_map();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_tag();
    let mut alt = xdice::cbor_reader::CborIn::new(data);
    let _ = alt.read_null();
});
