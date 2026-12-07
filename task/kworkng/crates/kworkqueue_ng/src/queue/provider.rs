// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Concrete partition acquisition and protected demand publication.
//!
//! An immutable registration belongs to QueuePartition. Its payload refers back to Queue
//! weakly, so neither an idle provider nor queued demand creates an owning cycle.
//! Publication only changes dispatch state. The returned service-only Waker is
//! invoked and released outside management locks, without retaining registration.

use alloc::sync::{Arc, Weak};

use kcpu_id_map::LogicalCpuId;
use kworkerpool_ng::{ExecutionProvider, ProviderBinding, ProviderRemainder};

use super::Queue;
use crate::work::execution::Execution;

/// One queue-owned binding to its CPU/category service.
pub(super) struct QueueProviderBinding {
    binding: ProviderBinding<QueueWorkAdapter>,
}

/// Weak management access; never owns the externally stored Work.
pub struct QueueWorkAdapter {
    queue: Weak<Queue>,
    cpu: LogicalCpuId,
}

impl QueueWorkAdapter {
    pub(super) fn new(queue: Weak<Queue>, cpu: LogicalCpuId) -> Self {
        Self { queue, cpu }
    }
}

impl QueueProviderBinding {
    pub(super) fn new(binding: ProviderBinding<QueueWorkAdapter>) -> Self {
        Self { binding }
    }

    pub(super) fn detachment_completion(&self) -> Arc<kcompletion::Completion> {
        self.binding.detachment_completion()
    }

    /// The caller drained ordinary Work and holds no management lock. Dispatch
    /// detachment may complete waiters, including concurrent queue shutdowns.
    pub(super) fn detach(&self) {
        self.binding.detach();
    }

    /// Called under partition protection, with no Work guard held. Arc cloning
    /// does not invoke the provider's RawWaker clone callback.
    pub(super) fn publish(&self) -> Arc<core::task::Waker> {
        self.binding.publish()
    }
}

impl ExecutionProvider for QueueWorkAdapter {
    type Execution = Execution;

    fn acquire(&self) -> (Option<Execution>, ProviderRemainder) {
        let Some(queue) = self.queue.upgrade() else {
            return (None, ProviderRemainder::Empty);
        };
        // The accepted running slot retains Queue, while unsafe publication keeps
        // Work/captures live. Neither relies on this temporary upgraded reference.
        let (execution, has_more) = queue.claim_with_demand(self.cpu);
        let remainder = if has_more {
            ProviderRemainder::More
        } else {
            ProviderRemainder::Empty
        };
        (execution, remainder)
    }
}

unittest::path_mod_test!(
    provider_unittest,
    "../../ut-tests/queue_provider_unittest.rs"
);
