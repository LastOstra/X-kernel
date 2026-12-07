// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! CPU-bound bounded BH execution and retained continuation requests.
//!
//! Management retains demand before issuing the independent service kick. At a
//! budget exit this service requests another opportunity if demand remains. An
//! enqueue racing an empty exit supplies its own kick. The provider must retain
//! requests made during a pass, serialize all passes on the selected CPU and
//! never call run_pass inline from its Waker. No normal worker thread is involved.

use alloc::sync::Arc;
use core::{num::NonZeroUsize, task::Waker};

use kcpu_id_map::LogicalCpuId;

use crate::{ExecutionProvider, ProviderBinding, ProviderDispatcher};

mod services;
pub use services::{BottomHalfServices, PrepareError as BottomHalfPrepareError};
unittest::path_mod_test!(bottom_half_unittest, "../ut-tests/bottom_half_unittest.rs");
mod wake;

/// The two independently serviced kernel BH categories.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BottomHalfPriority {
    /// Ordinary BH work, delivered through kirq's Tasklet vector.
    Normal,
    /// High-priority BH work, delivered through kirq's High vector.
    High,
}

/// One CPU's BH dispatcher, turn budget and independent continuation capability.
///
/// Preparation binds allocation-free local/remote notification but does not
/// register a global softirq action or create workers. Providers bind one shared
/// service per CPU/category and retain its entry while queues can use it.
pub struct BottomHalfService<S> {
    cpu: LogicalCpuId,
    dispatch: Arc<ProviderDispatcher<S>>,
    budget: NonZeroUsize,
    kick: Arc<Waker>,
}

/// Rejection before any provider selection or callback effect.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BottomHalfRunError {
    /// Task, BH-disabled task or hardirq context cannot execute BH callbacks.
    InvalidContext,
    /// The softirq is running on a CPU other than this service's placement.
    WrongCpu,
}

impl<S> BottomHalfService<S> {
    /// Prepares one CPU/category dispatcher and its independent notification Waker.
    ///
    /// Call in allocation-capable task context after CPU-map initialization.
    /// Preparation allocates; later notifications and passes reuse this storage.
    /// The provider must install the matching Tasklet/High action, retain this
    /// service and ensure target CPU initialization before exposing producers.
    /// On IPI-capable systems the runtime enables fixed notifications. A non-IPI
    /// single-CPU runtime uses only the local softirq path. No hotplug is supported.
    /// This constructor does not register an action or publish global readiness.
    ///
    /// # Errors
    /// Returns [`BottomHalfPrepareError::CpuUnavailable`] if cpu is absent from the boot map.
    pub fn new(
        cpu: LogicalCpuId,
        priority: BottomHalfPriority,
        budget: NonZeroUsize,
    ) -> Result<Self, BottomHalfPrepareError> {
        let kick = wake::prepare(cpu, priority)?;
        Ok(Self {
            cpu,
            dispatch: ProviderDispatcher::new(),
            budget,
            kick,
        })
    }

    /// Retains the dispatcher for a management provider bound to this CPU/category.
    ///
    /// Pair with this service's notification Waker, not another service's kick.
    /// Clones an existing Arc without allocating.
    #[doc(hidden)]
    pub fn dispatch(&self) -> Arc<ProviderDispatcher<S>> {
        self.dispatch.clone()
    }

    /// Retains a notification capability containing only CPU/category identity.
    ///
    /// The Waker owns no service, Queue, Work or provider registration. Cloning the
    /// Arc does not allocate or call RawWaker::clone. The provider must keep its
    /// action/service alive until all producers and in-flight passes are drained.
    #[doc(hidden)]
    pub fn notification_waker(&self) -> Arc<Waker> {
        self.kick.clone()
    }

    /// Registers one provider on this service and returns its dispatch binding.
    ///
    /// The caller does not need the dispatcher: publish/detach go through the
    /// returned binding. Registration is persistent until detach/drop.
    ///
    /// # Context
    /// Requires sleepable task context; registration allocates.
    ///
    /// # Panics
    /// Panics if called outside sleepable task context.
    pub fn bind_provider(&self, provider: S) -> ProviderBinding<S> {
        assert!(
            ktask::is_sleepable_context(),
            "provider registration requires sleepable task context"
        );
        let registration = self.dispatch.register_provider(provider);
        ProviderBinding::new(
            self.dispatch.clone(),
            registration,
            self.notification_waker(),
        )
    }

    /// Binds a prepared dispatcher to its local BH execution policy.
    ///
    /// Queue bindings must use this same dispatcher and service kick. The kick
    /// must durably request a later pass on cpu, including when called during a
    /// pass; it must be IRQ-safe and retain no Work, Queue or provider registration.
    /// It must not invoke business work inline. Prepare outside spinlocked/IRQ
    /// paths; construction does not publish readiness or install a handler.
    #[cfg(unittest)]
    pub(crate) fn with_dispatch(
        cpu: LogicalCpuId,
        budget: NonZeroUsize,
        dispatch: Arc<ProviderDispatcher<S>>,
        kick: Arc<Waker>,
    ) -> Self {
        Self {
            cpu,
            dispatch,
            budget,
            kick,
        }
    }
}

impl<S: ExecutionProvider> BottomHalfService<S> {
    /// Executes a bounded pass in the provider's serial local softirq context.
    ///
    /// Holds no service/management lock across callbacks or continuation kicks.
    /// The budget counts empty provider inspections too, not time or callback
    /// duration. Providers must exclude recursive/concurrent local passes and
    /// callbacks must not sleep. This check validates context, not serialization.
    ///
    /// # Errors
    /// Returns InvalidContext or WrongCpu before acquiring any Work. In particular,
    /// a hardirq interrupting softirq is rejected, not treated as a BH execution.
    ///
    /// # Panics
    /// Propagates acquisition, callback, cleanup and Waker panics. No panic recovery
    /// or implicit completion of an abandoned acquired execution is provided.
    pub fn run_pass(&self) -> Result<(), BottomHalfRunError> {
        if !kirq::context::is_softirq_context() {
            return Err(BottomHalfRunError::InvalidContext);
        }
        // kirq's softirq runner keeps preemption disabled across the entire action.
        if khal::percpu::this_cpu_id() != self.cpu {
            return Err(BottomHalfRunError::WrongCpu);
        }
        if self.dispatch.run_bounded_pass(self.budget) {
            self.kick.wake_by_ref();
        }
        Ok(())
    }
}
