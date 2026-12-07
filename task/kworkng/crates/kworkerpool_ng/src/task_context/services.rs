// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Complete boot-CPU coverage owned privately until construction succeeds.

use alloc::{sync::Arc, vec::Vec};
use core::{num::NonZeroUsize, task::Waker};

use kcpu_id_map::LogicalCpuId;
use ktime_types::TimeSpan;

use super::{
    ExecutionProvider, ProviderBinding, TaskContextConfig, TaskContextFreezePolicy,
    TaskContextService,
    runtime::{RuntimeError, TaskContextCpuRuntime, validate_idle_interval},
};

/// Owns each CPU's runtime, not an additional copy of its CPU/readiness state.
/// A successful constructor covers the fixed boot CPU set; no partially built
/// collection escapes. Integration must retain this owner until all producers
/// stop, providers drain/detach, and stop completes. Drop does not block or stop
/// runtimes implicitly. Global registration and category selection live elsewhere.
pub struct TaskContextServices<S> {
    config: Arc<TaskContextConfig>,
    runtimes: Vec<TaskContextCpuRuntime<S>>,
}

impl<S: ExecutionProvider + Send + Sync + 'static> TaskContextServices<S> {
    /// Returns the matching dispatcher and prepared notification for a boot CPU.
    ///
    /// Lookup and reference cloning allocate nothing. Returns None for a CPU outside
    /// this set. The owner must keep services running until bound providers are drained
    /// and detached; a retained binding does not prevent explicit service stop.
    #[doc(hidden)]
    pub fn binding(
        &self,
        cpu: LogicalCpuId,
    ) -> Option<(Arc<crate::ProviderDispatcher<S>>, Arc<Waker>)> {
        self.service(cpu)
            .map(|service| (service.dispatch.clone(), service.notification_waker()))
    }

    /// Returns whether this set covers `cpu` without exposing its dispatcher.
    pub fn has_service(&self, cpu: LogicalCpuId) -> bool {
        self.service(cpu).is_some()
    }

    /// Returns the prepared notification capability for `cpu`.
    pub fn notification_waker(&self, cpu: LogicalCpuId) -> Option<Arc<Waker>> {
        self.service(cpu)
            .map(|service| service.notification_waker())
    }

    /// Registers one provider for `cpu` and returns its dispatch binding.
    ///
    /// Registration and the notification capability are established together;
    /// the caller never sees the dispatcher. The returned binding owns the
    /// persistent registration until detach/drop.
    ///
    /// # Context
    /// Requires sleepable task context; registration allocates. Returns None for
    /// a CPU outside this service set.
    ///
    /// # Panics
    /// Panics if called outside sleepable task context.
    pub fn bind_provider(&self, cpu: LogicalCpuId, provider: S) -> Option<ProviderBinding<S>> {
        let service = self.service(cpu)?;
        assert!(
            ktask::is_sleepable_context(),
            "provider registration requires sleepable task context"
        );
        let registration = service.dispatch.register_provider(provider);
        Some(ProviderBinding::new(
            service.dispatch.clone(),
            registration,
            service.notification_waker(),
        ))
    }

    /// Starts a dedicated service set with an immutable PM participation policy.
    ///
    /// Cooperative services freeze managers and workers only at unlocked loop
    /// and idle boundaries, after acquired execution and cleanup have returned.
    /// All bound providers must permit those boundaries: do not bind PM/RTC or
    /// recovery work here, and ensure callbacks can finish without frozen tasks.
    /// This does not pause queues, stop IRQ/BH producers or implement SMP suspend.
    /// Stop/join requires thaw first. Every caller must choose a policy explicitly;
    /// there is no implicit KeepRunning default.
    ///
    /// # Errors
    /// Returns the same validation/startup errors as the per-CPU runtime starter.
    ///
    /// # Panics
    /// Propagates the task/timer and allocation invariants of the per-CPU runtime starter.
    pub fn start_with_policy(
        limit: NonZeroUsize,
        idle_for: TimeSpan,
        policy: TaskContextFreezePolicy,
    ) -> Result<Self, RuntimeError> {
        if !ktask::is_sleepable_context() {
            return Err(RuntimeError::InvalidContext);
        }
        validate_idle_interval(idle_for)?;
        let config = Arc::new(TaskContextConfig {
            limit,
            idle_for,
            policy,
        });
        let config_for_start = config.clone();
        let mut cpus = Vec::new();
        kcpu_id_map::for_each_present_logical_cpu(|_, cpu, _| cpus.push(cpu));
        Self::start_with(&cpus, config, |cpu| {
            TaskContextCpuRuntime::start_with_config(cpu, config_for_start.clone())
        })
    }

    /// The boot map supplies unique sorted CPUs. The injected starter must retain
    /// sleepable context, return a matching runtime, and clean up its own failed
    /// attempt; it must not publish providers or any partially prepared service.
    fn start_with(
        cpus: &[LogicalCpuId],
        config: Arc<TaskContextConfig>,
        mut start: impl FnMut(LogicalCpuId) -> Result<TaskContextCpuRuntime<S>, RuntimeError>,
    ) -> Result<Self, RuntimeError> {
        if cpus.is_empty() {
            return Err(RuntimeError::CpuUnavailable);
        }
        let mut runtimes: Vec<TaskContextCpuRuntime<S>> = Vec::with_capacity(cpus.len());
        for &cpu in cpus {
            match start(cpu) {
                Ok(runtime) => runtimes.push(runtime),
                Err(error) => {
                    // No service was exposed, so these runtimes have no providers
                    // or business callbacks. Preserve the original startup error.
                    while let Some(runtime) = runtimes.pop() {
                        runtime.stop().expect("startup rollback remains sleepable");
                    }
                    return Err(error);
                }
            }
        }
        Ok(Self { config, runtimes })
    }

    /// The immutable configuration shared by every CPU in this set.
    pub fn config(&self) -> &TaskContextConfig {
        &self.config
    }

    /// Resolves exact boot CPU identity without allocating or inventing a fallback.
    pub(super) fn service(&self, cpu: LogicalCpuId) -> Option<&TaskContextService<S>> {
        self.runtimes
            .binary_search_by_key(&cpu, |runtime| runtime.shared.cpu)
            .ok()
            .map(|index| self.runtimes[index].shared.as_ref())
    }

    /// Joins all services in reverse construction order after provider teardown.
    /// Not Queue shutdown: caller must stop producers and drain/detach every provider
    /// first, and must not execute this operation inside an owned worker/manager.
    /// Repeated calls after complete stop are harmless. References alone do not
    /// authorize publishing new demand during or after this operation.
    /// With Cooperative services, release every freeze guard covering these
    /// managers/workers before waiting for stop. Stop does not thaw them; joining
    /// while retaining their freeze credentials creates a caller-owned wait cycle.
    ///
    /// # Errors
    /// Invalid context returns before stopping any CPU service.
    ///
    /// # Panics
    /// Propagates unexpected nonzero manager exits.
    pub fn stop(&self) -> Result<(), RuntimeError> {
        if !ktask::is_sleepable_context() {
            return Err(RuntimeError::InvalidContext);
        }
        for runtime in self.runtimes.iter().rev() {
            runtime.stop().expect("joined teardown remains sleepable");
        }
        Ok(())
    }
}

unittest::path_mod_test!(
    services_unittest,
    "../../ut-tests/normal_services_unittest.rs"
);
