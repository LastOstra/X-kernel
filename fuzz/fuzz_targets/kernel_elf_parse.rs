// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(elf) = kernel_elf_loader::KernelElf::parse(data) else {
        return;
    };

    let _ = elf.image_size();
    let _ = elf.entry_point_vaddr();
    let (start, end) = elf.image_vaddr_range();
    let _ = elf.paddr_for_vaddr(0, start);
    let _ = elf.paddr_for_vaddr(0, end.saturating_sub(1));
    let _ = elf.find_symbol_value("");

    for seg in elf.load_segments() {
        let _ = (seg.vaddr, seg.memsz, seg.file_data.len());
    }
});
