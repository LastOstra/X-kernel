// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use khal::time::monotonic_time;
use posix_types::{PosixClockTicks, UserPtr};
use unittest::def_test;

#[def_test]
fn times_with_null_buffer_returns_elapsed_ticks() {
    let elapsed_ticks =
        || PosixClockTicks::from_time_span(monotonic_time().span_since_origin()).as_raw() as isize;
    let before = elapsed_ticks();
    let result = super::sys_times(UserPtr::default()).expect("times(NULL) must succeed");
    let after = elapsed_ticks();

    assert!((before..=after).contains(&result));
}
