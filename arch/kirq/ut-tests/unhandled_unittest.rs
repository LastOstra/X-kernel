// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use super::{UNCLAIMED_LIMIT, UnhandledIrqState};

#[unittest::def_test]
fn first_and_power_of_two_reports_account_for_every_event() {
    let mut state = UnhandledIrqState::new();
    let mut observed = 0;
    for count in 1u64..=1024 {
        match state.record() {
            Some(report) => {
                assert!(count.is_power_of_two());
                assert_eq!(report.count, count);
                observed += report.suppressed + 1;
                assert_eq!(observed, count);
            }
            None => assert!(!count.is_power_of_two()),
        }
    }
}

#[unittest::def_test]
fn suppressed_tail_is_retained_until_the_next_report() {
    let mut state = UnhandledIrqState::new();
    for _ in 0..7 {
        let _ = state.record();
    }
    assert_eq!(state.count, 7);
    assert_eq!(state.suppressed, 3);
    let report = state.record().expect("eighth unhandled dispatch reports");
    assert_eq!(report.count, 8);
    assert_eq!(report.suppressed, 3);
    assert_eq!(state.suppressed, 0);
}

#[unittest::def_test]
fn every_power_of_two_is_a_single_report_boundary() {
    for bit in 1..64 {
        let boundary = 1u64 << bit;
        let mut state = UnhandledIrqState {
            count: boundary - 1,
            consecutive: boundary - 1,
            suppressed: boundary / 2 - 1,
        };
        let report = state.record().expect("power-of-two boundary reports");
        assert_eq!(report.count, boundary);
        assert_eq!(report.suppressed, boundary / 2 - 1);
        assert!(state.record().is_none());
    }
}

#[unittest::def_test]
fn saturation_reports_once_and_never_wraps() {
    let mut state = UnhandledIrqState {
        count: u64::MAX - 1,
        consecutive: u64::MAX - 1,
        suppressed: u64::MAX - (1u64 << 63) - 1,
    };
    let report = state.record().expect("first saturation reports");
    assert_eq!(report.count, u64::MAX);
    assert_eq!(report.suppressed, u64::MAX - (1u64 << 63) - 1);
    for _ in 0..16 {
        assert!(state.record().is_none());
    }
    assert_eq!(state.count, u64::MAX);
    state.suppressed = u64::MAX;
    assert!(state.record().is_none());
    assert_eq!(state.suppressed, u64::MAX);
}

#[unittest::def_test]
fn unclaimed_limit_reports_and_requests_masking() {
    let mut state = UnhandledIrqState {
        count: UNCLAIMED_LIMIT - 1,
        consecutive: UNCLAIMED_LIMIT - 1,
        suppressed: 0,
    };
    let report = state.record().expect("the unclaimed limit reports");
    assert_eq!(report.count, UNCLAIMED_LIMIT);
    assert!(report.mask);
    assert!(state.record().is_none());
}

#[unittest::def_test]
fn handled_dispatch_keeps_sampling_but_restarts_storm_protection() {
    let mut state = UnhandledIrqState {
        count: UNCLAIMED_LIMIT - 1,
        consecutive: UNCLAIMED_LIMIT - 1,
        suppressed: 7,
    };
    state.reset_streak();
    assert_eq!(
        (state.count, state.consecutive, state.suppressed),
        (UNCLAIMED_LIMIT - 1, 0, 7)
    );
    // Crossing the lifetime limit must not mask a line that just made progress.
    assert!(state.record().is_none());
    assert_eq!(state.suppressed, 8);
    for _ in 1..UNCLAIMED_LIMIT - 1 {
        if let Some(report) = state.record() {
            assert!(!report.mask);
        }
    }
    let report = state
        .record()
        .expect("a fresh full streak must request masking");
    assert!(report.mask);
    assert_eq!(report.count, 2 * UNCLAIMED_LIMIT - 1);
    assert_eq!(report.consecutive, UNCLAIMED_LIMIT);
}

#[unittest::def_test]
fn alternating_handled_dispatches_do_not_restart_reporting() {
    let mut state = UnhandledIrqState::new();
    let mut observed = 0;
    for count in 1u64..=4096 {
        state.reset_streak();
        match state.record() {
            Some(report) => {
                assert!(count.is_power_of_two());
                assert_eq!(report.count, count);
                assert_eq!(report.consecutive, 1);
                assert!(!report.mask);
                observed += report.suppressed + 1;
                assert_eq!(observed, count);
            }
            None => assert!(!count.is_power_of_two()),
        }
    }
}

#[unittest::def_test]
fn saturated_lifetime_count_does_not_disable_storm_protection() {
    let mut state = UnhandledIrqState {
        count: u64::MAX,
        consecutive: UNCLAIMED_LIMIT - 1,
        suppressed: 12,
    };
    let report = state
        .record()
        .expect("masking remains independent of log saturation");
    assert!(report.mask);
    assert_eq!(report.count, u64::MAX);
    assert_eq!(report.consecutive, UNCLAIMED_LIMIT);
    assert_eq!(report.suppressed, 12);
    state.reset_streak();
    assert!(state.record().is_none());
}
