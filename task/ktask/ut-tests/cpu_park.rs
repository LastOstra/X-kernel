// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert, assert_eq, def_test};

use super::*;

#[def_test(serial)]
fn remote_event_pause_and_cpu_release_can_be_repeated() {
    for _ in 0..3 {
        let parked = ParkedCpus::acquire(TimeSpan::from_secs(5)).unwrap();
        assert_eq!(parked.remote_cpu_count(), kcpu_id_map::nr_cpus() - 1);
        for participant in &parked.participants {
            assert_eq!(participant.state.acknowledged.load(Ordering::Acquire), 1);
            assert!(participant.work.is_queued());
        }
        khal::time::busy_wait(TimeSpan::from_micros(100));
        drop(parked);
        crate::yield_now();
    }
}

static LATE_COMPLETIONS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn park_after_rollback(argument: *mut ()) {
    with_park_state(argument, |state| {
        while !state.release.load(Ordering::Acquire) {
            core::hint::spin_loop();
        }
        park(state);
        if state.acknowledged.load(Ordering::Acquire) == 1 {
            LATE_COMPLETIONS.fetch_add(1, Ordering::Release);
        }
    });
}

#[def_test(serial)]
fn timeout_joins_callbacks_that_acknowledge_only_after_release() {
    let remote_count = kcpu_id_map::nr_cpus() - 1;
    if remote_count > 0 {
        LATE_COMPLETIONS.store(0, Ordering::Relaxed);
        let result = ParkedCpus::acquire_inner_impl(
            TimeSpan::from_millis(10),
            ParkMode::Software,
            park_after_rollback,
        );
        assert!(matches!(result, Err(CpuParkError::TimedOut)));
        assert_eq!(LATE_COMPLETIONS.load(Ordering::Acquire), remote_count);
        let retry = ParkedCpus::acquire(TimeSpan::from_secs(5)).unwrap();
        assert_eq!(retry.remote_cpu_count(), remote_count);
    }
}
