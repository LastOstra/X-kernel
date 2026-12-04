// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Linux load averages and thread counts at /proc/loadavg.

use alloc::{format, string::String};

/// Linux rounds in the scheduler's 11-bit fixed-point precision before
/// presenting two decimals; sysinfo exposes those same values shifted to 16.
fn hundredths(load: u64) -> u64 {
    const FIXED_ONE: u64 = 1 << 11;
    let rounded = (load >> (16 - 11)) + FIXED_ONE / 200;
    (rounded / FIXED_ONE) * 100 + (rounded % FIXED_ONE) * 100 / FIXED_ONE
}

pub(super) fn read() -> String {
    let [one, five, fifteen] = ktask::load_averages().map(hundredths);
    let running = ktask::runnable_task_count();
    let total = ktask::freezer::active_task_count();
    let last_pid = kprocess::try_current_user_process().map_or_else(
        || kidentity::root_pid_namespace().last_allocated_nr(),
        |process| process.active_pid_namespace().last_allocated_nr(),
    );
    format!(
        "{}.{:02} {}.{:02} {}.{:02} {running}/{total} {last_pid}\n",
        one / 100,
        one % 100,
        five / 100,
        five % 100,
        fifteen / 100,
        fifteen % 100
    )
}

unittest::path_mod_test!(tests, "../../ut-tests/loadavg.rs");
