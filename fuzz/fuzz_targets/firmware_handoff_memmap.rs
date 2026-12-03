// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use core::mem::{align_of, size_of};

use firmware_handoff::efi::{BootMemmapRef, LinuxEfiBootMemmapHeader, classify_memory_type};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let hdr_size = size_of::<LinuxEfiBootMemmapHeader>();
    let align = align_of::<LinuxEfiBootMemmapHeader>();
    if data.len() < hdr_size {
        return;
    }

    // Mainline exposes `from_ptr` only; copy into an aligned buffer first.
    // `align_offset` returns `usize::MAX` when it cannot align, which would
    // panic in the harness. Derive the offset from the allocation address
    // instead: for a power-of-two alignment it is always in `0..align`.
    let mut storage = vec![0u8; data.len() + align];
    let offset = (storage.as_mut_ptr() as usize).wrapping_neg() & (align - 1);
    let slice = &mut storage[offset..offset + data.len()];
    slice.copy_from_slice(data);

    // `from_ptr` trusts `map_size` when building the descriptor slice; keep the
    // harness itself in-bounds so ASAN crashes reflect parser bugs, not setup.
    // SAFETY: `slice` is at least `hdr_size` bytes (checked above), so the read
    // covers a fully initialized `LinuxEfiBootMemmapHeader`. `read_unaligned`
    // only relaxes alignment; the pointer is non-null and the allocation is
    // live for the duration of this call. The later `from_ptr` path still
    // requires the 8-byte alignment established by `offset` above.
    let header_probe =
        unsafe { core::ptr::read_unaligned(slice.as_ptr().cast::<LinuxEfiBootMemmapHeader>()) };
    if hdr_size.saturating_add(header_probe.map_size) > data.len() {
        return;
    }

    // SAFETY: `slice` is aligned for `LinuxEfiBootMemmapHeader` and holds the
    // header plus at least `map_size` descriptor bytes.
    let Ok(memmap) = (unsafe { BootMemmapRef::from_ptr(slice.as_ptr().cast()) }) else {
        return;
    };

    let header = memmap.header();
    let _ = (
        header.map_size,
        header.desc_size,
        header.desc_ver,
        header.map_key,
        header.buff_size,
    );
    for entry in memmap.entries() {
        let kind = classify_memory_type(entry.memory_type());
        let _ = (
            entry.phys_start(),
            entry.phys_end(),
            entry.size(),
            entry.kind(),
            kind,
            entry.type_name(),
            entry.is_usable_ram(),
            entry.is_linear_mapping_candidate(),
            kind.is_linear_mapping_candidate(),
        );
    }
});
