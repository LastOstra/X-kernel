// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use core::sync::atomic::Ordering;

use unittest::{assert_eq, def_test};

use super::Sample;

#[def_test]
fn samples_wait_until_due_and_retry_failed_delivery() {
    let sample = Sample::new();
    let mut sent = 0;
    sample.poll(500, || {
        sent += 1;
        true
    });
    assert_eq!(sent, 0);
    sample.next_due_ns.store(100, Ordering::Release);
    sample.period_ns.store(50, Ordering::Release);
    sample.poll(99, || {
        sent += 1;
        true
    });
    assert_eq!(sent, 0);
    sample.poll(100, || {
        sent += 1;
        false
    });
    assert_eq!(sample.next_due_ns.load(Ordering::Acquire), 100);
    sample.poll(101, || {
        sent += 1;
        true
    });
    assert_eq!(sent, 2);
    assert_eq!(sample.next_due_ns.load(Ordering::Acquire), 151);
    sample.poll(150, || {
        sent += 1;
        true
    });
    assert_eq!(sent, 2);
}

#[def_test]
fn stopping_a_target_suppresses_sampling_and_preserves_replacement_deadline() {
    let sample = Sample::new();
    sample.next_due_ns.store(100, Ordering::Release);
    sample.period_ns.store(50, Ordering::Release);
    sample.poll(100, || {
        sample.period_ns.store(0, Ordering::Release);
        sample.next_due_ns.store(900, Ordering::Release);
        true
    });
    assert_eq!(sample.next_due_ns.load(Ordering::Acquire), 900);
    let mut sent = 0;
    sample.poll(1000, || {
        sent += 1;
        true
    });
    assert_eq!(sent, 0);
}
