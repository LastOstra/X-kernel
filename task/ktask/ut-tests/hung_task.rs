// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;

use ktime_types::TimeSpan;
use unittest::{assert, assert_eq, def_test};

use super::{TaskState, WaitRecord, observe};

#[def_test]
fn only_unchanged_nonzero_switches_are_reported() {
    let mut observed = WaitRecord::default();
    let threshold = TimeSpan::from_secs(1);
    assert_eq!(observed.sample(0, 0, threshold), None);
    assert_eq!(observed.sample(2, 10, threshold), None);
    assert_eq!(observed.sample(2, 1_000_000_009, threshold), None);
    assert_eq!(
        observed.sample(2, 1_000_000_010, threshold),
        Some(threshold)
    );
    assert!(observed.sample(2, 2_000_000_010, threshold).is_some());
    assert_eq!(observed.sample(4, 2_000_000_011, threshold), None);
    assert_eq!(observed.sample(4, 2_000_000_012, threshold), None);
}

#[def_test]
fn sleeping_mutex_waiter_has_a_stable_call_trace_and_possible_holder() {
    let lock = Arc::new(kmutex::Mutex::new(()));
    let idle = Arc::new(kcompletion::Completion::new());
    let held = lock.lock();
    let worker = crate::spawn({
        let lock = lock.clone();
        let idle = idle.clone();
        move || {
            drop(lock.lock());
            crate::with_expected_wait(|| crate::wait_for_completion(&idle)).unwrap();
        }
    });
    let deadline = khal::time::monotonic_time() + TimeSpan::from_secs(5);
    let threshold = TimeSpan::from_nanos(1);
    let sample = loop {
        if let Some(hung) = observe(&worker, khal::time::monotonic_time_nanos(), threshold)
            && let Some(stack) = hung.stack()
        {
            break Some((hung, stack.frame_count()));
        }
        if khal::time::monotonic_time() >= deadline {
            break None;
        }
        crate::yield_now();
    };
    let mut found_owner = false;
    if let Some((hung, _)) = &sample {
        hung.visit_possible_holder(|owner| {
            found_owner = owner.owner_key() == crate::current().owner_key()
        });
    }
    drop(held);
    let deadline = khal::time::monotonic_time() + TimeSpan::from_secs(5);
    while worker.state() != TaskState::BlockedIdle && khal::time::monotonic_time() < deadline {
        crate::yield_now();
    }
    let reached_idle = worker.state() == TaskState::BlockedIdle;
    let idle_reported = observe(&worker, khal::time::monotonic_time_nanos(), threshold).is_some();
    let stale_stack = sample
        .as_ref()
        .is_some_and(|(hung, _)| hung.stack().is_some());
    idle.complete_all();
    assert_eq!(worker.join(), 0);
    assert!(sample.is_some_and(|(hung, frames)| hung.lock_address.is_some() && frames > 1));
    assert!(found_owner);
    assert!(reached_idle);
    assert!(!idle_reported);
    assert!(!stale_stack);
}
