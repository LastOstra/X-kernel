// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;

use unittest::def_test;

use super::*;
use crate::ProviderRemainder;

struct Empty;
impl crate::ExecutionProvider for Empty {
    type Execution = Empty;

    fn acquire(&self) -> (Option<Empty>, ProviderRemainder) {
        (None, ProviderRemainder::Empty)
    }
}
impl crate::AcquiredExecution for Empty {
    fn run(self) {
        panic!("empty source cannot execute");
    }
}

fn limit() -> NonZeroUsize {
    NonZeroUsize::new(1).unwrap()
}
fn idle() -> TimeSpan {
    TimeSpan::from_millis(10)
}
fn config() -> Arc<TaskContextConfig> {
    Arc::new(TaskContextConfig {
        limit: limit(),
        idle_for: idle(),
        policy: TaskContextFreezePolicy::KeepRunning,
    })
}
fn cpus() -> Vec<LogicalCpuId> {
    let mut cpus = Vec::new();
    kcpu_id_map::for_each_present_logical_cpu(|_, cpu, _| cpus.push(cpu));
    cpus
}

/// Successful construction covers every actual boot CPU before returning.
///
/// # Panics
/// Panics on missing/misrouted services, partial stop or retained service ownership.
#[def_test]
fn normal_services_cover_boot_cpus_and_join_all() {
    let services = TaskContextServices::<Empty>::start_with_policy(limit(), idle(), TaskContextFreezePolicy::KeepRunning).unwrap();
    let present = cpus();
    assert_eq!(services.runtimes.len(), present.len());
    let weak: Vec<_> = services
        .runtimes
        .iter()
        .map(|runtime| Arc::downgrade(&runtime.shared))
        .collect();
    for &cpu in &present {
        let service = services.service(cpu).unwrap();
        assert_eq!(service.cpu, cpu);
        assert!(service.is_ready());
        let (dispatch, kick) = services.binding(cpu).unwrap();
        assert!(Arc::ptr_eq(&dispatch, &service.dispatch));
        assert!(Arc::ptr_eq(&kick, &service.notification_waker()));
    }
    assert!(services.service(usize::MAX.into()).is_none());
    assert!(services.binding(usize::MAX.into()).is_none());
    {
        let _irq = kspin::NoPreemptIrqSave::new();
        assert_eq!(services.stop(), Err(RuntimeError::InvalidContext));
    }
    assert!(
        present
            .iter()
            .all(|&cpu| services.service(cpu).unwrap().is_ready())
    );
    services.stop().unwrap();
    services.stop().unwrap();
    assert!(
        present
            .iter()
            .all(|&cpu| !services.service(cpu).unwrap().is_ready())
    );
    drop(services);
    assert!(weak.iter().all(|service| service.upgrade().is_none()));
}

/// Every failed startup prefix is joined without stopping an unrelated runtime.
///
/// # Panics
/// Panics on wrong error, partial service escape, retained tasks or cross-owner stop.
#[def_test]
fn normal_services_roll_back_each_failed_startup_prefix() {
    let present = cpus();
    let unrelated = TaskContextCpuRuntime::<Empty>::start(present[0], limit(), idle()).unwrap();
    for failed in 0..present.len() {
        let mut weak = Vec::new();
        let mut attempted = 0;
        let result = TaskContextServices::start_with(&present, config(), |cpu| {
            let index = attempted;
            attempted += 1;
            if index == failed {
                return Err(RuntimeError::CpuUnavailable);
            }
            let runtime = TaskContextCpuRuntime::<Empty>::start(cpu, limit(), idle())?;
            weak.push(Arc::downgrade(&runtime.shared));
            Ok(runtime)
        });
        assert!(matches!(result, Err(RuntimeError::CpuUnavailable)));
        assert_eq!(attempted, failed + 1);
        assert_eq!(weak.len(), failed);
        assert!(weak.iter().all(|service| service.upgrade().is_none()));
        assert!(unrelated.shared.is_ready());
    }
    unrelated.stop().unwrap();
}

#[def_test]
fn normal_services_join_started_prefix_on_entry_no_memory() {
    let present = cpus();
    for failed in 0..present.len() {
        let mut observed = Vec::new();
        let mut attempted = 0;
        let result = TaskContextServices::start_with(&present, config(), |cpu| {
            let index = attempted;
            attempted += 1;
            if index == failed {
                return Err(RuntimeError::NoMemory);
            }
            let runtime = TaskContextCpuRuntime::<Empty>::start(cpu, limit(), idle())?;
            observed.push(Arc::downgrade(&runtime.shared));
            Ok(runtime)
        });
        assert!(matches!(result, Err(RuntimeError::NoMemory)));
        assert_eq!(attempted, failed + 1);
        assert_eq!(observed.len(), failed);
        assert!(observed.iter().all(|service| service.upgrade().is_none()));
    }
}

/// Invalid collection input/context cannot activate a partial CPU set.
///
/// # Panics
/// Panics on invalid input acceptance or invoking a starter for empty coverage.
#[def_test]
fn normal_services_reject_before_startup() {
    for idle_for in [TimeSpan::MAX, TimeSpan::from_secs(u64::MAX)] {
        assert!(matches!(
            TaskContextServices::<Empty>::start_with_policy(limit(), idle_for, TaskContextFreezePolicy::KeepRunning),
            Err(RuntimeError::InvalidIdleInterval)
        ));
    }
    assert!(matches!(
        TaskContextServices::<Empty>::start_with_policy(limit(), TimeSpan::ZERO, TaskContextFreezePolicy::KeepRunning),
        Err(RuntimeError::InvalidIdleInterval)
    ));
    assert!(matches!(
        TaskContextServices::<Empty>::start_with(&[], config(), |_| unreachable!()),
        Err(RuntimeError::CpuUnavailable)
    ));
    let _irq = kspin::NoPreemptIrqSave::new();
    assert!(matches!(
        TaskContextServices::<Empty>::start_with_policy(limit(), idle(), TaskContextFreezePolicy::KeepRunning),
        Err(RuntimeError::InvalidContext)
    ));
}

#[def_test(serial)]
fn public_normal_services_policy_is_explicit_and_default_remains_nonfreezable() {
    for policy in [
        super::super::TaskContextFreezePolicy::KeepRunning,
        super::super::TaskContextFreezePolicy::Cooperative,
    ] {
        let services = TaskContextServices::<Empty>::start_with_policy(limit(), idle(), policy).unwrap();
        assert_eq!(services.config().policy, policy);
        for runtime in &services.runtimes {
            assert_eq!(runtime.shared.config.policy, policy);
        }
        services.stop().unwrap();
    }
    let services = TaskContextServices::<Empty>::start_with_policy(limit(), idle(), TaskContextFreezePolicy::KeepRunning).unwrap();
    for runtime in &services.runtimes {
        assert_eq!(
            runtime.shared.config.policy,
            super::super::TaskContextFreezePolicy::KeepRunning
        );
    }
    services.stop().unwrap();
}
