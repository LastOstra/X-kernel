// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(fdt) = rs_fdtree::LinuxFdt::new(data) else {
        return;
    };

    let _ = fdt.total_size();
    let _ = fdt.root_model();
    let _ = fdt.root_compatible();
    let _ = fdt.chosen_bootargs();
    let _ = fdt.chosen_stdout_path();

    if let Some(chosen) = fdt.chosen() {
        let _ = chosen.bootargs();
    }
    if let Some(chosen) = fdt.chosen() {
        let _ = chosen.stdout_path();
    }
    if let Some(ic) = fdt.interrupt_controller() {
        let _ = ic.compatible();
    }
    if let Some(dice) = fdt.dice() {
        if let Some(regions) = dice.regions() {
            for region in regions {
                let _ = (region.starting_address, region.size);
            }
        }
    }

    for region in fdt.memory_regions() {
        let _ = (region.starting_address, region.size);
    }
    for region in fdt.reserved_memory_regions() {
        let _ = (region.starting_address, region.size);
    }
    for node in fdt.reserved_memory_nodes() {
        let _ = node.name;
        let _ = node.compatible();
    }
    for reservation in fdt.mem_reservations() {
        let _ = (reservation.starting_address, reservation.size);
    }

    // Drive path / alias resolution with bytes derived from the input so the
    // fuzzer can explore find_node / resolve_node without a second corpus.
    let path = core::str::from_utf8(data.get(..32).unwrap_or(data)).unwrap_or("/");
    let _ = fdt.find_node(path);
    let _ = fdt.resolve_node(path);
    let _ = fdt.find_compatible(path);
});
