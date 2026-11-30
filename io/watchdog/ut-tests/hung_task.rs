// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use ktime_types::TimeSpan;
use unittest::{assert, assert_eq, def_test};

use super::{Control, Policy};

#[def_test]
fn controls_adjust_timing_and_report_budget() {
    let mut policy = Policy::new();
    assert!(policy.update(Control::Timeout, 120));
    assert_eq!(policy.period(), TimeSpan::from_secs(120));
    assert!(policy.update(Control::Interval, 3));
    assert_eq!(policy.period(), TimeSpan::from_secs(3));
    assert!(policy.update(Control::Timeout, 1));
    assert_eq!(policy.period(), TimeSpan::from_secs(1));
    assert!(policy.update(Control::Timeout, 0));
    assert!(policy.period().is_zero());
    assert!(!policy.update(Control::Timeout, -1));
    assert!(policy.update(Control::Warnings, 1));
    assert!(policy.note_detection(false));
    assert!(!policy.note_detection(false));
    assert!(policy.note_detection(true));
    assert_eq!(policy.detections, 3);
    assert!(!policy.update(Control::DetectCount, 1));
    assert!(policy.update(Control::DetectCount, 0));
    assert!(policy.update(Control::Warnings, -1));
    assert!(policy.note_detection(false));
    assert_eq!(policy.warnings_left, -1);
    assert!(policy.update(Control::AllCpuBacktrace, 1));
    assert!(!policy.update(Control::AllCpuBacktrace, 2));
    assert!(policy.update(Control::SysInfo, 0x49));
    assert!(!policy.update(Control::SysInfo, 0x2));
}

#[def_test(serial)]
fn scanner_reports_a_timed_uninterruptible_wait() {
    let timeout = Control::Timeout.value() as i64;
    let before = Control::DetectCount.value();
    assert!(Control::Timeout.set(0));
    let waiter = ktask::spawn_with_name(
        || {
            let queue = ktask::WaitQueue::new();
            queue.wait_timeout_until(TimeSpan::from_secs(4), || false);
        },
        "hung-task-test".into(),
    );
    assert!(Control::Timeout.set(1));
    let result = ktask::with_expected_wait(|| waiter.join());
    let after = Control::DetectCount.value();
    assert!(Control::Timeout.set(timeout));
    assert_eq!(result, 0);
    assert!(after > before);
}
