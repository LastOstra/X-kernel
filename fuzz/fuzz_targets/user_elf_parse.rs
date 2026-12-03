// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(builder) = kernel_elf_parser::ELFHeadersBuilder::new(data) else {
        return;
    };

    let Ok(range) = builder.ph_range() else {
        return;
    };
    let start = usize::try_from(range.start).ok();
    let end = usize::try_from(range.end).ok();
    let (Some(start), Some(end)) = (start, end) else {
        return;
    };
    if start > end || end > data.len() {
        return;
    }

    let Ok(headers) = builder.build(&data[start..end]) else {
        return;
    };

    let Ok(parser) = kernel_elf_parser::ELFParser::new(&headers, 0) else {
        return;
    };

    let _ = parser.entry();
    let _ = parser.phnum();
    let _ = parser.phent();
    let _ = parser.phdr();
    let _ = parser.base();
    for ph in parser.headers().ph.iter() {
        let _ = (
            ph.offset,
            ph.virtual_addr,
            ph.physical_addr,
            ph.file_size,
            ph.mem_size,
            ph.align,
            ph.get_type(),
        );
    }
});
