// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Tight budget so malformed loops cannot hang the harness.
    let mut vm = kbpf::Vm::new().with_instruction_limit(256);
    let _ = vm.run(data);
});
