// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert_eq, def_test};

use super::*;

const HOST_NS: u64 = 52_758_098_925;

#[def_test]
fn cumulative_counter_is_idempotent_and_rejects_regression() {
    let mut keeper = Timekeeper::INITIAL;
    let mut cursor = Cursor {
        total_ns: 0,
        accounted_sleep: TimeSpan::ZERO,
    };
    let now = MonotonicInstant::from_span_since_origin(TimeSpan::from_secs(2));
    let before = keeper.snapshot(now);
    assert_eq!(cursor.apply(&mut keeper, 0, now), Ok(false));
    assert_eq!(cursor.apply(&mut keeper, HOST_NS, now), Ok(true));
    assert_eq!(cursor.apply(&mut keeper, HOST_NS, now), Ok(false));
    assert_eq!(cursor.apply(&mut keeper, HOST_NS + 7, now), Ok(true));
    assert_eq!(
        cursor.apply(&mut keeper, HOST_NS - 1, now),
        Err(HostSleepError::CounterRegressed)
    );
    let after = keeper.snapshot(now);
    assert_eq!(before.monotonic, after.monotonic);
    let delta = TimeSpan::from_nanos(HOST_NS + 7);
    assert_eq!(after.realtime.duration_since(before.realtime), Ok(delta));
    assert_eq!(
        after.boottime.saturating_duration_since(before.boottime),
        delta
    );
}

#[def_test]
fn failed_host_injection_can_retry_without_losing_or_duplicating_time() {
    let mut keeper = Timekeeper::INITIAL;
    let mut cursor = Cursor {
        total_ns: 9,
        accounted_sleep: TimeSpan::ZERO,
    };
    let now = MonotonicInstant::from_span_since_origin(TimeSpan::from_secs(2));
    keeper
        .set_realtime_checked(ktime_types::SystemTime::from_unix_seconds(1_000), now)
        .unwrap();
    assert_eq!(
        cursor.apply(&mut keeper, HOST_NS + 9, MonotonicInstant::ORIGIN),
        Err(HostSleepError::Timekeeper(
            SleepTimeError::InvalidMonotonicBaseline
        ))
    );
    assert_eq!(cursor.apply(&mut keeper, HOST_NS + 9, now), Ok(true));
    assert_eq!(cursor.apply(&mut keeper, HOST_NS + 9, now), Ok(false));
    assert_eq!(keeper.sleep_time, TimeSpan::from_nanos(HOST_NS));
}

#[def_test]
fn independent_sleep_measurement_cannot_be_injected_twice() {
    let mut keeper = Timekeeper::INITIAL;
    let mut cursor = Cursor {
        total_ns: 0,
        accounted_sleep: TimeSpan::ZERO,
    };
    let now = MonotonicInstant::from_span_since_origin(TimeSpan::from_secs(2));
    keeper
        .inject_sleeptime(TimeSpan::from_nanos(HOST_NS), now)
        .unwrap();
    assert_eq!(
        cursor.apply(&mut keeper, HOST_NS, now),
        Err(HostSleepError::OverlappingSource)
    );
    assert_eq!(cursor.apply(&mut keeper, HOST_NS, now), Ok(false));
    assert_eq!(cursor.apply(&mut keeper, HOST_NS + 7, now), Ok(true));
    assert_eq!(keeper.sleep_time, TimeSpan::from_nanos(HOST_NS + 7));
}
