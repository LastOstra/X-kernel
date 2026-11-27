// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use khal::time::monotonic_time;
use ksignal::Signo;
use ktime_types::{ClockId, CpuClockKind, TaskCputime, TimeSpan};
use posix_types::ITimerType;
use unittest::def_test;

use super::ProcessTimerManager;
use crate::{
    CpuClockDomain, PosixTimerConfig, Tid, TimerDelivery, TimerSignal,
    posix_timer::{PosixTimerCreateNotify, PosixTimerSigValue},
};

struct InactiveOrigin;

impl ksignal::TimerSignalOrigin for InactiveOrigin {
    fn complete(&self, _: i32, _: u64) -> ksignal::SignalDequeueAction {
        ksignal::SignalDequeueAction::Drop
    }
}

fn configuration(
    clock: ClockId,
    notify: PosixTimerCreateNotify,
) -> kerrno::KResult<PosixTimerConfig> {
    configuration_target(clock, None, notify)
}

/// Builds a configuration with an explicit per-thread clock target. `tid`
/// `Some` marks a `CPUCLOCK_PERTHREAD` timer driven by that thread's clocks.
fn configuration_target(
    clock: ClockId,
    clock_target: Option<Tid>,
    notify: PosixTimerCreateNotify,
) -> kerrno::KResult<PosixTimerConfig> {
    PosixTimerConfig::new(
        clock,
        clock_target,
        notify,
        alloc::sync::Weak::<InactiveOrigin>::new(),
        ksignal::TimerSignalTarget::process(alloc::sync::Weak::new()),
    )
}

fn cpu_sample(utime_ns: u64, stime_ns: u64, runtime_ns: u64) -> TaskCputime {
    TaskCputime {
        utime: utime_ns,
        stime: stime_ns,
        sum_exec_runtime: runtime_ns,
    }
}

#[def_test]
fn configuration_rejects_unsupported_clock() {
    assert!(matches!(
        configuration(ClockId::MonotonicRaw, PosixTimerCreateNotify::None),
        Err(kerrno::KError::InvalidInput)
    ));
}

#[def_test]
fn process_cpu_posix_timer_uses_scheduler_runtime() {
    let mut manager = ProcessTimerManager::new(1);
    let timer_id = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGALRM,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(5), &cpu_sample(0, 0, 10),)
        .unwrap()
        .finish();

    assert!(manager.poll_cpu_timers(cpu_sample(100, 100, 14)).is_empty());
    assert_eq!(manager.poll_cpu_timers(cpu_sample(0, 0, 15)).len(), 1);
}

#[def_test]
fn deleted_timer_rejects_completion_before_releasing_ownership() {
    let origin = alloc::sync::Arc::new(InactiveOrigin);
    let weak = alloc::sync::Arc::downgrade(&origin);
    let mut manager = ProcessTimerManager::new(1);
    let timer_id = manager
        .create_posix_timer(
            PosixTimerConfig::new(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                None,
                PosixTimerCreateNotify::None,
                weak,
                ksignal::TimerSignalTarget::process(alloc::sync::Weak::new()),
            )
            .unwrap(),
        )
        .unwrap();
    let sequence = manager.posix_timer_signal_seq(timer_id).unwrap();
    let retired = manager.delete_posix_timer(timer_id).unwrap();
    assert_eq!(alloc::sync::Arc::weak_count(&origin), 1);
    assert!(
        manager
            .get_posix_timer(timer_id, &cpu_sample(0, 0, 0))
            .is_err()
    );
    assert!(!manager.on_timer_signal_dequeued(timer_id, sequence, &cpu_sample(0, 0, 0)));
    assert!(matches!(
        manager.delete_posix_timer(timer_id),
        Err(kerrno::KError::InvalidInput)
    ));
    manager.next_posix_timer_id = timer_id;
    let successor = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::None,
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(successor, timer_id);
    assert!(!manager.on_timer_signal_dequeued(successor, sequence, &cpu_sample(0, 0, 0)));
    drop(retired);
    assert_eq!(alloc::sync::Arc::weak_count(&origin), 0);
    assert!(
        manager
            .get_posix_timer(successor, &cpu_sample(0, 0, 0))
            .is_ok()
    );
    drop(manager.delete_posix_timer(successor).unwrap());
}

#[def_test]
fn cleared_timer_map_retains_owners_until_unlocked_release() {
    let origin = alloc::sync::Arc::new(InactiveOrigin);
    let mut manager = ProcessTimerManager::new(1);
    for _ in 0..2 {
        let weak = alloc::sync::Arc::downgrade(&origin);
        let timer_id = manager
            .create_posix_timer(
                PosixTimerConfig::new(
                    ClockId::ProcessCpu(CpuClockKind::Sched),
                    None,
                    PosixTimerCreateNotify::None,
                    weak,
                    ksignal::TimerSignalTarget::process(alloc::sync::Weak::new()),
                )
                .unwrap(),
            )
            .unwrap();
        manager
            .set_posix_timer(
                timer_id,
                false,
                TimeSpan::ZERO,
                TimeSpan::from_nanos(10), &cpu_sample(0, 0, 0),)
            .unwrap()
            .finish();
    }
    let sequence = manager.posix_timer_signal_seq(1).unwrap();
    let next_sequence = manager.next_posix_signal_seq;
    assert!(manager.any_cpu_timer_armed());
    let retired = manager.clear_posix_timers();
    assert!(manager.posix_timers.is_empty());
    assert!(!manager.any_cpu_timer_armed());
    assert_eq!(manager.next_posix_signal_seq, next_sequence);
    assert_eq!(alloc::sync::Arc::weak_count(&origin), 2);
    assert!(!manager.on_timer_signal_dequeued(1, sequence, &cpu_sample(0, 0, 0)));
    drop(manager.clear_posix_timers());
    assert_eq!(alloc::sync::Arc::weak_count(&origin), 2);
    drop(retired);
    assert_eq!(alloc::sync::Arc::weak_count(&origin), 0);
}

#[def_test]
fn generation_exhaustion_rejects_creation_without_consuming_identity() {
    let mut manager = ProcessTimerManager::new(1);
    manager.next_posix_signal_seq = Some(u64::MAX);
    let timer_id = manager
        .create_posix_timer(
            configuration(ClockId::Monotonic, PosixTimerCreateNotify::None).unwrap(),
        )
        .unwrap();
    assert_eq!(manager.posix_timer_signal_seq(timer_id), Some(u64::MAX));
    assert_eq!(manager.next_posix_signal_seq, None);
    let next_id = manager.next_posix_timer_id;
    let rejected = manager
        .create_posix_timer_with_id(
            configuration(ClockId::Monotonic, PosixTimerCreateNotify::None).unwrap(),
            |_| panic!("exhausted generation must reject before ID allocation"),
        )
        .unwrap_err();
    let (error, _config) = rejected.into_parts();
    assert_eq!(error, kerrno::KError::InvalidInput);
    assert_eq!(manager.next_posix_timer_id, next_id);
    assert_eq!(manager.posix_timers.len(), 1);
    drop(manager.delete_posix_timer(timer_id).unwrap());
    drop(manager.clear_posix_timers());
    assert_eq!(manager.next_posix_signal_seq, None);
}

#[def_test]
fn generation_exhaustion_preserves_armed_timer_and_allows_deletion() {
    let mut manager = ProcessTimerManager::new(1);
    let timer_id = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::None,
            )
            .unwrap(),
        )
        .unwrap();
    manager.next_posix_signal_seq = Some(u64::MAX);
    assert!(
        manager
            .set_posix_timer(
                -1,
                false,
                TimeSpan::ZERO,
                TimeSpan::ZERO, &cpu_sample(0, 0, 0))
            .is_err()
    );
    assert_eq!(manager.next_posix_signal_seq, Some(u64::MAX));
    assert!(matches!(
        manager.set_posix_timer(
            timer_id,
            false,
            TimeSpan::ZERO,
            TimeSpan::MAX, &cpu_sample(0, 0, 1),),
        Err(kerrno::KError::InvalidInput)
    ));
    assert_eq!(manager.next_posix_signal_seq, Some(u64::MAX));
    manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::from_nanos(3),
            TimeSpan::from_nanos(10), &cpu_sample(0, 0, 0),)
        .unwrap()
        .finish();
    let before = manager
        .get_posix_timer(timer_id, &cpu_sample(0, 0, 0))
        .unwrap();
    assert!(matches!(
        manager.set_posix_timer(
            timer_id,
            false,
            TimeSpan::ZERO,
            TimeSpan::ZERO, &cpu_sample(0, 0, 0)),
        Err(kerrno::KError::InvalidInput)
    ));
    assert_eq!(
        manager
            .get_posix_timer(timer_id, &cpu_sample(0, 0, 0))
            .unwrap(),
        before
    );
    assert_eq!(manager.posix_timer_signal_seq(timer_id), Some(u64::MAX));
    drop(manager.delete_posix_timer(timer_id).unwrap());
    assert!(manager.posix_timers.is_empty());
}

#[def_test]
fn prepared_configuration_publishes_only_when_consumed() {
    let mut manager = ProcessTimerManager::new(1);
    let config = configuration(ClockId::Monotonic, PosixTimerCreateNotify::None).unwrap();
    let next_id = manager.next_posix_timer_id;
    let next_sequence = manager.next_posix_signal_seq;
    assert!(manager.posix_timers.is_empty());
    let timer_id = manager.create_posix_timer(config).unwrap();
    assert_eq!(timer_id, next_id);
    assert_eq!(manager.posix_timer_signal_seq(timer_id), next_sequence);
    assert!(!manager.any_cpu_timer_armed());
    drop(manager.delete_posix_timer(timer_id).unwrap());
    assert!(manager.posix_timers.is_empty());
}

#[def_test]
fn rejected_admission_returns_configuration_without_publishing() {
    let mut manager = ProcessTimerManager::new(1);
    let config = configuration(
        ClockId::ProcessCpu(CpuClockKind::Sched),
        PosixTimerCreateNotify::Signal {
            signo: Signo::SIGRTMIN,
            target_tid: Some(42),
            value: PosixTimerSigValue::TimerId,
        },
    )
    .unwrap();
    let next_id = manager.next_posix_timer_id;
    let next_sequence = manager.next_posix_signal_seq;
    let rejected = manager
        .create_posix_timer_with_id(config, |_| Err(kerrno::KError::InvalidInput))
        .unwrap_err();
    assert!(manager.posix_timers.is_empty());
    assert_eq!(manager.next_posix_timer_id, next_id);
    assert_eq!(manager.next_posix_signal_seq, next_sequence);
    assert!(!manager.any_cpu_timer_armed());

    let (error, config) = rejected.into_parts();
    assert_eq!(error, kerrno::KError::InvalidInput);
    let timer_id = manager.create_posix_timer(config).unwrap();
    assert_eq!(timer_id, next_id);
    assert_eq!(manager.posix_timer_signal_seq(timer_id), next_sequence);
    manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(1), &cpu_sample(0, 0, 0),)
        .unwrap()
        .finish();
    let deliveries = manager.poll_cpu_timers(cpu_sample(1, 0, 1));
    assert_eq!(deliveries.len(), 1);
    assert!(matches!(
        deliveries.as_slice(),
        [TimerDelivery::Thread {
            tid: 42,
            signal: TimerSignal::Posix {
                notification,
                ..
            },
        }] if notification.signo() == Signo::SIGRTMIN && notification.receipt().unwrap().timer_id() == timer_id
    ));
}

#[def_test]
fn test_any_cpu_timer_armed_tracks_arm_and_disarm() {
    let mut manager = ProcessTimerManager::new(1);
    assert!(!manager.any_cpu_timer_armed());

    // Wall-clock itimers never arm the CPU-timer gate.
    manager.set_itimer(
        ITimerType::Real,
        TimeSpan::from_nanos(10),
        TimeSpan::from_nanos(10),
        cpu_sample(0, 0, 0),
    );
    assert!(!manager.any_cpu_timer_armed());

    manager.set_itimer(
        ITimerType::Virtual,
        TimeSpan::ZERO,
        TimeSpan::from_nanos(10),
        cpu_sample(0, 0, 0),
    );
    assert!(manager.any_cpu_timer_armed());

    // One-shot expiry disarms through update(); the gate mirrors that.
    manager.poll_cpu_timers(cpu_sample(10, 0, 10));
    assert!(!manager.any_cpu_timer_armed());

    // Process-CPU POSIX timers participate in the gate.
    let timer_id = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGRTMIN,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::from_nanos(5),
            TimeSpan::from_nanos(5), &cpu_sample(0, 0, 0),)
        .unwrap()
        .finish();
    assert!(manager.any_cpu_timer_armed());
    drop(manager.delete_posix_timer(timer_id).unwrap());
    assert!(!manager.any_cpu_timer_armed());
}

#[def_test]
fn test_process_timer_manager_set_itimer_returns_previous_values() {
    let mut manager = ProcessTimerManager::new(1);

    let (old_interval, old_remained) = manager.set_itimer(
        ITimerType::Virtual,
        TimeSpan::from_nanos(11),
        TimeSpan::from_nanos(22),
        cpu_sample(0, 0, 0),
    );
    assert_eq!(old_interval.as_secs(), 0);
    assert_eq!(old_remained.as_secs(), 0);

    let (old_interval, old_remained) = manager.set_itimer(
        ITimerType::Virtual,
        TimeSpan::from_nanos(33),
        TimeSpan::from_nanos(44),
        cpu_sample(0, 0, 0),
    );
    assert_eq!(old_interval.subsec_nanos(), 11);
    assert_eq!(old_remained.subsec_nanos(), 22);

    let (interval, remained) = manager.get_itimer(ITimerType::Virtual, cpu_sample(0, 0, 0));
    assert_eq!(interval.subsec_nanos(), 33);
    assert_eq!(remained.subsec_nanos(), 44);
}

/// CPU-timer expiry consumes the raw tick split, never the adjusted view.
///
/// Review counterexample: raw `(utime, stime) = (1ms, 1ms)` against a 10ms
/// scheduler runtime adjusts to a 5ms/5ms split. A 4ms ITIMER_VIRTUAL or
/// ITIMER_PROF deadline must not fire at that raw sample — Linux
/// `posix-cpu-timers` feeds raw values into expiry, and the adjusted view is
/// reserved for times/getrusage/wait.
#[def_test]
fn cpu_timer_expiry_uses_raw_split_not_adjusted() {
    let mut manager = ProcessTimerManager::new(1);
    // Raw 1ms user + 1ms system against 10ms runtime: adjustment would scale
    // the split to 5ms/5ms (PROF sum 10ms), past both 4ms deadlines.
    let sample = cpu_sample(1_000_000, 1_000_000, 10_000_000);

    manager.set_itimer(
        ITimerType::Virtual,
        TimeSpan::ZERO,
        TimeSpan::from_millis(4),
        sample,
    );
    manager.set_itimer(
        ITimerType::Prof,
        TimeSpan::ZERO,
        TimeSpan::from_millis(4),
        sample,
    );
    // The deadlines sit on the raw clock: VIRTUAL at 1ms + 4ms = 5ms user
    // time, PROF at 2ms + 4ms = 6ms user+system. An adjusted now (5ms user)
    // would already reach the VIRTUAL deadline and fire early.
    assert!(manager.poll_cpu_timers(sample).is_empty());
    // The reported remaining is raw too: at 2ms raw user time the 5ms
    // deadline has 3ms left.
    let (_, remained) = manager.get_itimer(
        ITimerType::Virtual,
        cpu_sample(2_000_000, 1_000_000, 10_000_000),
    );
    assert_eq!(remained, TimeSpan::from_millis(3));

    // Positive control: once the raw counters reach the deadlines both fire
    // (user 5ms >= VIRTUAL 5ms; user + system 6ms >= PROF 6ms).
    let reached = cpu_sample(5_000_000, 1_000_000, 10_000_000);
    assert_eq!(manager.poll_cpu_timers(reached).len(), 2);
}

/// The tick fastpath's earliest-deadline cache is derived per CPU-clock base.
///
/// `cpu_timer_nextevt` returns `[PROF, VIRT, SCHED]`, `u64::MAX` where that
/// base has no armed timer. Deadlines are read in each base's own clock units,
/// matching how the tick compares its running-accumulator sample: `utime+stime`
/// for PROF, `utime` for VIRT, `sum_exec_runtime` for SCHED.
#[def_test]
fn cpu_timer_nextevt_caches_earliest_per_base() {
    let mut manager = ProcessTimerManager::new(1);
    assert_eq!(
        manager.cpu_timer_nextevt(),
        [u64::MAX, u64::MAX, u64::MAX]
    );

    // Arm VIRT at 22ns and PROF at 30ns from the origin sample; each lands on
    // its own base and leaves SCHED inactive.
    manager.set_itimer(
        ITimerType::Virtual,
        TimeSpan::ZERO,
        TimeSpan::from_nanos(22),
        cpu_sample(0, 0, 0),
    );
    manager.set_itimer(
        ITimerType::Prof,
        TimeSpan::ZERO,
        TimeSpan::from_nanos(30),
        cpu_sample(0, 0, 0),
    );
    assert_eq!(manager.cpu_timer_nextevt(), [30, 22, u64::MAX]);

    // Disarming PROF returns only its base to inactive.
    manager.set_itimer(
        ITimerType::Prof,
        TimeSpan::ZERO,
        TimeSpan::ZERO,
        cpu_sample(0, 0, 0),
    );
    assert_eq!(manager.cpu_timer_nextevt(), [u64::MAX, 22, u64::MAX]);
}

#[def_test]
fn cpu_timer_nextevt_uses_earliest_posix_sched_deadline() {
    let mut manager = ProcessTimerManager::new(1);
    let first = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGALRM,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    let second = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGALRM,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();

    // Two process-CPU POSIX timers relative to a 100ns scheduler clock arm at
    // 150ns and 130ns; the cache must hold the earlier of the two on SCHED.
    manager
        .set_posix_timer(
            first,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(50), &cpu_sample(0, 0, 100),)
        .unwrap()
        .finish();
    manager
        .set_posix_timer(
            second,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(30), &cpu_sample(0, 0, 100),)
        .unwrap()
        .finish();
    assert_eq!(manager.cpu_timer_nextevt(), [u64::MAX, u64::MAX, 130]);
}

#[def_test]
fn test_posix_timer_signal_seq_invalidates_stale_signal() {
    let mut manager = ProcessTimerManager::new(1);
    let timer_id = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGRTMIN,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    let (_, delivery) = manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(1), &cpu_sample(0, 0, 0),)
        .unwrap()
        .finish();
    assert!(delivery.is_none());

    let delivery = manager
        .poll_cpu_timers(cpu_sample(1, 0, 1))
        .into_iter()
        .next()
        .expect("timer delivery");
    let stale_signal_seq = match delivery {
        TimerDelivery::Process(TimerSignal::Posix { notification, .. }) => {
            notification.receipt().unwrap().signal_seq()
        }
        _ => panic!("expected a POSIX timer signal"),
    };

    manager.next_posix_signal_seq = Some(stale_signal_seq + (1u64 << 32));

    let _ = manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(10), &cpu_sample(0, 0, 1),)
        .unwrap()
        .finish();
    assert!(!manager.on_timer_signal_dequeued(
        timer_id,
        stale_signal_seq, &cpu_sample(0, 0, 1),));
    let current_seq = manager.posix_timer_signal_seq(timer_id).unwrap();
    assert_eq!(current_seq as u32, stale_signal_seq as u32);
    assert_ne!(current_seq, stale_signal_seq);
}

/// POSIX delivers at most one notification per pending timer signal. An
/// interval that elapses between the last collection (the alarm task) and
/// the delivery belongs to that notification's overrun, and must not be
/// delivered as a second signal.
#[def_test]
fn dequeued_notification_absorbs_intervals_due_before_delivery() {
    let mut manager = ProcessTimerManager::new(1);
    let timer_id = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGALRM,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    let (_, delivery) = manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::from_nanos(3),
            TimeSpan::from_nanos(2), &cpu_sample(0, 0, 0),)
        .unwrap()
        .finish();
    assert!(delivery.is_none());
    // The first interval produces the notification; the two intervals that
    // elapse afterwards are still uncollected when it is dequeued.
    let delivery = manager
        .poll_cpu_timers(cpu_sample(2, 0, 2))
        .into_iter()
        .next()
        .expect("timer delivery");
    let signal_seq = match delivery {
        TimerDelivery::Process(TimerSignal::Posix { notification, .. }) => {
            notification.receipt().unwrap().signal_seq()
        }
        _ => panic!("expected a POSIX timer signal"),
    };
    assert!(manager.on_timer_signal_dequeued(
        timer_id,
        signal_seq, &cpu_sample(0, 0, 8),));
    // Both elapsed intervals belong to the delivered notification.
    assert_eq!(manager.get_posix_timer_overrun(timer_id), Ok(2));
    // They were absorbed, so the timer stays quiet until the next interval.
    assert!(
        manager
            .poll_cpu_timers(cpu_sample(8, 0, 8))
            .is_empty()
    );
    assert_eq!(
        manager
            .poll_cpu_timers(cpu_sample(11, 0, 11))
            .len(),
        1
    );
}

/// The dequeue catch-up advances the interval schedule, so the alarm entry
/// must follow the new deadline. Without the re-arm the next alarm wakeup
/// finds no expiry to report and a periodic timer silently stops
/// notifying.
#[def_test]
fn dequeued_notification_rearms_the_advanced_alarm() {
    let mut manager = ProcessTimerManager::new(1);
    let timer_id = manager
        .create_posix_timer(
            configuration(
                ClockId::Monotonic,
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGRTMIN,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    // Arm with an absolute deadline one second in the past: the arming
    // itself reports the expirations (whatever the clock's granularity is)
    // and re-arms the alarm for the advanced period.
    let past = monotonic_time()
        .span_since_origin()
        .saturating_sub(TimeSpan::from_secs(1));
    let (_, delivery) = manager
        .set_posix_timer(
            timer_id,
            true,
            TimeSpan::from_millis(1),
            past, &cpu_sample(0, 0, 0),)
        .unwrap()
        .finish();
    let TimerDelivery::Process(TimerSignal::Posix { notification, .. }) =
        delivery.expect("a past deadline expires on arming")
    else {
        panic!("expected a POSIX timer signal");
    };
    let signal_seq = notification.receipt().unwrap().signal_seq();
    let armed_after_arming = manager
        .posix_timer_alarm_deadline(timer_id)
        .expect("arming re-arms the next period");
    // The catch-up can only fold intervals the clock has already passed, so
    // wait for the armed deadline in the clock's own domain: the bound is
    // expressed on that same clock so a slow tick cannot end the wait
    // early. A clock that stops advancing fails the assertion below rather
    // than hanging the suite.
    let wait_limit = armed_after_arming + TimeSpan::from_secs(5);
    while armed_after_arming.saturating_duration_since(monotonic_time()) > TimeSpan::ZERO
        && wait_limit.saturating_duration_since(monotonic_time()) > TimeSpan::ZERO
    {
        ktask::sleep(TimeSpan::from_millis(1));
    }
    assert!(
        manager.on_timer_signal_dequeued(timer_id, signal_seq, &cpu_sample(0, 0, 0),)
    );
    let armed_after_dequeue = manager
        .posix_timer_alarm_deadline(timer_id)
        .expect("the dequeue re-arms the advanced period");
    assert!(
        armed_after_dequeue.saturating_duration_since(armed_after_arming) > TimeSpan::ZERO,
        "the dequeue must re-arm the advanced period: armed={armed_after_arming:?} now={:?}",
        monotonic_time()
    );
}

/// The dequeue sampling gate admits exactly the notifications the manager
/// will accept: a stale generation, a timer whose clock ignores the CPU
/// totals, and an unknown timer never need the sample.
#[def_test]
fn dequeue_cpu_time_gate_matches_the_manager_admission() {
    let mut manager = ProcessTimerManager::new(1);
    let timer_id = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGALRM,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::from_nanos(3),
            TimeSpan::from_nanos(2), &cpu_sample(0, 0, 0),)
        .unwrap()
        .finish();
    let delivery = manager
        .poll_cpu_timers(cpu_sample(2, 0, 2))
        .into_iter()
        .next()
        .expect("timer delivery");
    let TimerDelivery::Process(TimerSignal::Posix { notification, .. }) = delivery else {
        panic!("expected a POSIX timer signal");
    };
    let signal_seq = notification.receipt().unwrap().signal_seq();
    assert_eq!(
        manager.posix_timer_dequeue_cpu_domain(timer_id, signal_seq),
        Some(CpuClockDomain::Group)
    );

    // Re-arming bumps the generation: an in-flight notification from the
    // previous one is dropped by the manager, so the dequeue path must not
    // pay for the sample either.
    manager
        .set_posix_timer(
            timer_id,
            false,
            TimeSpan::from_nanos(3),
            TimeSpan::from_nanos(2), &cpu_sample(0, 0, 2),)
        .unwrap()
        .finish();
    assert!(
        manager
            .posix_timer_dequeue_cpu_domain(timer_id, signal_seq)
            .is_none()
    );

    // A wall-clock timer never consumes the sampled totals: assert with
    // its own generation so the clock check, not the generation check,
    // decides the answer.
    let wall_clock_id = manager
        .create_posix_timer(
            configuration(
                ClockId::Monotonic,
                PosixTimerCreateNotify::Signal {
                    signo: Signo::SIGRTMIN,
                    target_tid: None,
                    value: PosixTimerSigValue::TimerId,
                },
            )
            .unwrap(),
        )
        .unwrap();
    let wall_clock_seq = manager
        .posix_timer_signal_seq(wall_clock_id)
        .expect("live timer");
    assert!(
        manager
            .posix_timer_dequeue_cpu_domain(wall_clock_id, wall_clock_seq)
            .is_none()
    );

    // Unknown timers are not sampled.
    assert!(
        manager
            .posix_timer_dequeue_cpu_domain(i32::MAX, signal_seq)
            .is_none()
    );
}

/// A POSIX timer binds any CPU-clock kind (PROF/VIRT/SCHED) in either scope
/// from the already-decoded semantic clock; the FD-encoded ABI is decoded once
/// at the syscall boundary, not here. Process and thread CPU clocks share the
/// scope-neutral `Cpu` kind (the scope rides in `clock_target`), so both are
/// accepted; the raw/coarse wall clocks have no POSIX-timer mapping and are
/// rejected.
#[def_test]
fn configuration_accepts_cpu_clock_kinds_in_both_scopes() {
    for kind in [CpuClockKind::Prof, CpuClockKind::Virt, CpuClockKind::Sched] {
        assert!(
            configuration(ClockId::ProcessCpu(kind), PosixTimerCreateNotify::None).is_ok(),
            "process CPU clock kind {kind:?} must be accepted"
        );
        assert!(
            configuration(ClockId::ThreadCpu(kind), PosixTimerCreateNotify::None).is_ok(),
            "thread CPU clock kind {kind:?} must be accepted (per-thread timers)"
        );
    }
    for clock in [
        ClockId::MonotonicRaw,
        ClockId::RealtimeCoarse,
        ClockId::MonotonicCoarse,
    ] {
        assert!(
            configuration(clock, PosixTimerCreateNotify::None).is_err(),
            "clock {clock:?} has no POSIX-timer mapping"
        );
    }
}

/// Each POSIX CPU-clock kind caches its deadline on its own base, sharing
/// that base with the interval timer of the same kind — Linux keeps both
/// users in one `posix_cputimers.bases[]` entry and the tick reads a single
/// `nextevt` per base.
#[def_test]
fn posix_cpu_timer_kinds_route_to_their_bases() {
    let mut manager = ProcessTimerManager::new(1);
    let signal = |signo| PosixTimerCreateNotify::Signal {
        signo,
        target_tid: None,
        value: PosixTimerSigValue::TimerId,
    };
    let prof = manager
        .create_posix_timer(configuration(ClockId::ProcessCpu(CpuClockKind::Prof), signal(Signo::SIGALRM)).unwrap())
        .unwrap();
    let virt = manager
        .create_posix_timer(configuration(ClockId::ProcessCpu(CpuClockKind::Virt), signal(Signo::SIGRTMIN)).unwrap())
        .unwrap();
    manager
        .set_posix_timer(
            prof,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(40),
            &cpu_sample(0, 0, 0),
        )
        .unwrap()
        .finish();
    manager
        .set_posix_timer(
            virt,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(30),
            &cpu_sample(0, 0, 0),
        )
        .unwrap()
        .finish();
    assert_eq!(manager.cpu_timer_nextevt(), [40, 30, u64::MAX]);

    // A later ITIMER_PROF deadline must not raise the shared PROF base above
    // the earlier POSIX deadline, and an earlier one wins in the same slot.
    manager.set_itimer(
        ITimerType::Prof,
        TimeSpan::ZERO,
        TimeSpan::from_nanos(50),
        cpu_sample(0, 0, 0),
    );
    assert_eq!(manager.cpu_timer_nextevt(), [40, 30, u64::MAX]);
    manager.set_itimer(
        ITimerType::Prof,
        TimeSpan::ZERO,
        TimeSpan::from_nanos(20),
        cpu_sample(0, 0, 0),
    );
    assert_eq!(manager.cpu_timer_nextevt(), [20, 30, u64::MAX]);

    drop(manager.delete_posix_timer(prof).unwrap());
    drop(manager.delete_posix_timer(virt).unwrap());
    assert_eq!(manager.cpu_timer_nextevt(), [20, u64::MAX, u64::MAX]);
}

/// A `CPUCLOCK_PERTHREAD` timer arms on its target thread's bases, never the
/// group's: it publishes `thread_cpu_timer_nextevt(tid)`, is polled only by
/// `poll_thread_cpu_timers(tid, ..)`, and gates `any_thread_cpu_timer_armed(tid)`
/// — while the group pass and every other thread see nothing. Mirrors Linux
/// splitting `task_struct.posix_cputimers` from `signal_struct.posix_cputimers`.
#[def_test]
fn per_thread_cpu_timer_partitions_from_the_group() {
    let mut manager = ProcessTimerManager::new(1);
    let signal = |signo| PosixTimerCreateNotify::Signal {
        signo,
        target_tid: None,
        value: PosixTimerSigValue::TimerId,
    };
    let target: Tid = 77;
    let sibling: Tid = 78;
    let thread_prof = manager
        .create_posix_timer(
            configuration_target(
                ClockId::ThreadCpu(CpuClockKind::Prof),
                Some(target),
                signal(Signo::SIGALRM),
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(manager.posix_timer_clock_target(thread_prof), Some(target));

    manager
        .set_posix_timer(
            thread_prof,
            false,
            TimeSpan::ZERO,
            TimeSpan::from_nanos(40),
            &cpu_sample(0, 0, 0),
        )
        .unwrap()
        .finish();

    // The group base cache stays empty; only the target thread's PROF base is set.
    assert_eq!(manager.cpu_timer_nextevt(), [u64::MAX; 3]);
    assert_eq!(
        manager.thread_cpu_timer_nextevt(target),
        [40, u64::MAX, u64::MAX]
    );
    // The gate is thread-scoped: armed for the target, not for the group nor a
    // sibling thread.
    assert!(manager.any_thread_cpu_timer_armed(target));
    assert!(!manager.any_cpu_timer_armed());
    assert!(!manager.any_thread_cpu_timer_armed(sibling));

    // The group pass ignores it even past its deadline; the sibling thread pass
    // ignores it too; only the target thread's pass matures it.
    assert!(manager.poll_cpu_timers(cpu_sample(99, 99, 99)).is_empty());
    assert!(
        manager
            .poll_thread_cpu_timers(sibling, cpu_sample(99, 99, 99))
            .is_empty()
    );
    let deliveries = manager.poll_thread_cpu_timers(target, cpu_sample(40, 0, 0));
    assert_eq!(deliveries.len(), 1);
    match &deliveries[0] {
        TimerDelivery::Process(TimerSignal::Posix { notification, .. }) => {
            assert_eq!(notification.receipt().unwrap().timer_id(), thread_prof);
        }
        _ => panic!("expected a POSIX timer signal"),
    }
}

/// Every POSIX CPU timer reads its own clock from the one raw sample:
/// PROF expires on `utime+stime`, VIRT on `utime`, SCHED on the scheduler
/// runtime (Linux `store_samples` + per-base expiry selection). A sample that
/// only carries the split must never mature a SCHED timer, and vice versa.
#[def_test]
fn posix_cpu_timer_kinds_select_their_sample_clock() {
    let mut manager = ProcessTimerManager::new(1);
    let signal = |signo| PosixTimerCreateNotify::Signal {
        signo,
        target_tid: None,
        value: PosixTimerSigValue::TimerId,
    };
    let prof = manager
        .create_posix_timer(configuration(ClockId::ProcessCpu(CpuClockKind::Prof), signal(Signo::SIGALRM)).unwrap())
        .unwrap();
    let virt = manager
        .create_posix_timer(configuration(ClockId::ProcessCpu(CpuClockKind::Virt), signal(Signo::SIGALRM)).unwrap())
        .unwrap();
    let sched = manager
        .create_posix_timer(
            configuration(
                ClockId::ProcessCpu(CpuClockKind::Sched),
                signal(Signo::SIGALRM),
            )
            .unwrap(),
        )
        .unwrap();
    for timer_id in [prof, virt, sched] {
        manager
            .set_posix_timer(
                timer_id,
                false,
                TimeSpan::ZERO,
                TimeSpan::from_nanos(10),
                &cpu_sample(0, 0, 0),
            )
            .unwrap()
            .finish();
    }

    // utime+stime = 12 crosses PROF's deadline; utime = 6 and runtime = 1
    // stay under VIRT's and SCHED's.
    let deliveries = manager.poll_cpu_timers(cpu_sample(6, 6, 1));
    let ids: alloc::vec::Vec<i32> = deliveries
        .iter()
        .map(|delivery| match delivery {
            TimerDelivery::Process(TimerSignal::Posix { notification, .. }) => {
                notification.receipt().unwrap().timer_id()
            }
            _ => panic!("expected a POSIX timer signal"),
        })
        .collect();
    assert_eq!(ids, alloc::vec![prof]);

    // utime = runtime = 10 crosses both remaining deadlines while PROF is
    // already disarmed: the two remaining deliveries are exactly VIRT and
    // SCHED, proving they read different fields of the same sample.
    let deliveries = manager.poll_cpu_timers(cpu_sample(10, 10, 10));
    let mut ids: alloc::vec::Vec<i32> = deliveries
        .iter()
        .map(|delivery| match delivery {
            TimerDelivery::Process(TimerSignal::Posix { notification, .. }) => {
                notification.receipt().unwrap().timer_id()
            }
            _ => panic!("expected a POSIX timer signal"),
        })
        .collect();
    ids.sort_unstable();
    let mut expected = alloc::vec![virt, sched];
    expected.sort_unstable();
    assert_eq!(ids, expected);
    assert!(manager.poll_cpu_timers(cpu_sample(20, 20, 20)).is_empty());
}
