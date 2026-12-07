// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Shared inspection scheduling of execution providers, not individual Work.
//!
//! Each ProviderRegistration represents one association with this dispatch list. Its
//! payload supplies the management-side provider adapter. Publishers retain
//! the provider; a queued turn owns another Arc, transferred to ProviderInspection
//! when selected. Idle providers are not retained by the dispatcher. The provider's
//! Weak dispatcher identity prevents insertion into a different list without
//! creating a provider -> dispatcher -> provider strong-reference cycle.
//!
//! One IRQ-safe lock protects both list membership and every provider's demand
//! state. Inspection accesses the payload after unlocking. Finishing returns a
//! still-demanded provider to the tail before a later layer invokes acquired work.
//! Dropping an unfinished inspection conservatively requeues its demand: this
//! guard owns only a provider turn, NEVER an already-claimed Work execution. Once
//! detached, unfinished turn Drop retires its reference without requeueing.
//!
//! Only a retained-demand hint is returned here. The runtime must reconcile demand
//! with parked workers/BH continuation under its scheduling protocol. This unit
//! does not implement that protocol or Queue shutdown wiring. The management layer
//! owns the concrete provider. A live publisher must retain the service independently.
//! Dropping a dispatcher releases its list without a held spinlock; it is not Queue shutdown.
//! Only dispatcher/provider types cross the crate boundary for management binding.
//!
//! Detach rejects later notices and removes queued demand under the service lock.
//! Its independent completion also waits for references being released outside
//! that lock. Only the first detach owns completion closure, so a repeated caller
//! cannot acknowledge ahead of its unlocked removal cleanup. Inspection retirement
//! and detachment synchronize through ProviderDetachment; notification delivery occurs
//! after all service/control guards. Acquired callback completion is separate.

use alloc::sync::{Arc, Weak};
use core::{cell::UnsafeCell, num::NonZeroUsize, task::Waker};

use intrusive_collections::{LinkedList, intrusive_adapter, linked_list::AtomicLink};
use kcompletion::Completion;
use kspin::SpinNoIrq;

unittest::path_mod_test!(dispatch_unittest, "../ut-tests/dispatch_unittest.rs");

use crate::{
    execution::{AcquiredExecution, ExecutionProvider, ProviderRemainder},
    provider::ProviderState,
    provider_detachment::ProviderDetachment,
};

/// One shared service's ready queue of provider registrations awaiting inspection.
pub struct ProviderDispatcher<S> {
    /// Registrations currently ready for inspection; idle registrations are not linked.
    ready_providers: SpinNoIrq<LinkedList<ReadyProviderAdapter<S>>>,
}

/// Persistent provider registration and its pending-demand state.
/// It is linked into the dispatcher only while ready for inspection.
pub struct ProviderRegistration<S> {
    owner: Weak<ProviderDispatcher<S>>,
    links: AtomicLink,
    state: UnsafeCell<ProviderState>,
    detachment: Arc<ProviderDetachment>,
    payload: S,
}

// SAFETY: The private state is accessed only while its owning dispatcher's
// ready-queue lock is held, with ownership checked before notify. Other transitions
// use registrations taken from that same list. Payload access is shared and requires
// Sync; ownership may move between threads only when S is also Send. Links are
// managed by the intrusive list under that lock and never exposed separately.
unsafe impl<S: Send + Sync> Sync for ProviderRegistration<S> {}

intrusive_adapter!(ReadyProviderAdapter<S> = Arc<ProviderRegistration<S>>: ProviderRegistration<S> {
    links => AtomicLink
});

impl<S> ProviderRegistration<S> {
    /// Obtains the independent permanent receipt before any detach effect.
    /// Observe/wait only:
    /// callers must never complete or reset this dispatcher-owned receipt.
    pub fn detachment_completion(&self) -> Arc<Completion> {
        self.detachment.completion()
    }
}

/// A provider's persistent registration plus its prepared notification capability.
#[derive(Clone)]
pub struct ProviderBinding<S> {
    dispatch: Arc<ProviderDispatcher<S>>,
    registration: Arc<ProviderRegistration<S>>,
    kick: Arc<Waker>,
}

impl<S> ProviderBinding<S> {
    #[doc(hidden)]
    pub fn new(
        dispatch: Arc<ProviderDispatcher<S>>,
        registration: Arc<ProviderRegistration<S>>,
        kick: Arc<Waker>,
    ) -> Self {
        Self {
            dispatch,
            registration,
            kick,
        }
    }

    /// Builds an isolated binding for crate unit tests; production must use a service.
    #[doc(hidden)]
    pub fn new_test(provider: S, kick: Arc<Waker>) -> Self {
        let dispatch = ProviderDispatcher::new();
        let registration = dispatch.register_provider(provider);
        Self::new(dispatch, registration, kick)
    }

    /// Replaces the notification capability for controlled test wakeups.
    #[doc(hidden)]
    pub fn with_kick(mut self, kick: Arc<Waker>) -> Self {
        self.kick = kick;
        self
    }

    /// Holds one inspection turn for controlled concurrent test teardown.
    #[doc(hidden)]
    pub fn with_source_inspection<R>(&self, body: impl FnOnce() -> R) -> R {
        let inspection = self
            .dispatch
            .begin_inspection()
            .expect("test needs queued provider");
        let result = body();
        inspection.finish(ProviderRemainder::Empty);
        result
    }

    /// Publishes demand and returns the independent wake capability.
    pub fn publish(&self) -> Arc<Waker> {
        self.dispatch.notify(&self.registration);
        self.kick.clone()
    }

    /// Permanently detaches this provider from its dispatcher.
    pub fn detach(&self) {
        self.dispatch.detach(&self.registration);
    }

    /// Returns the provider's permanent detachment receipt.
    pub fn detachment_completion(&self) -> Arc<Completion> {
        self.registration.detachment_completion()
    }
}

impl<S: ExecutionProvider> ProviderBinding<S> {
    /// Runs one provider turn for crate unit tests.
    #[doc(hidden)]
    pub fn run_one_turn(&self) -> bool {
        self.dispatch.run_one_turn()
    }

    /// Runs a bounded provider pass for crate unit tests.
    #[doc(hidden)]
    pub fn run_bounded_pass(&self, budget: NonZeroUsize) -> bool {
        self.dispatch.run_bounded_pass(budget)
    }
}

/// Sole inspection turn; the borrow retains the service, the Arc retains the provider.
#[must_use = "finish inspection after observing demand; drop preserves a retry"]
pub(crate) struct ProviderInspection<'a, S> {
    dispatch: &'a ProviderDispatcher<S>,
    registration: Option<Arc<ProviderRegistration<S>>>,
    detachment: Arc<ProviderDetachment>,
}

impl<S> ProviderDispatcher<S> {
    /// Final demand observation and worker parking must exclude provider publication.
    /// The private caller may take the worker-state lock, but must not call any
    /// scheduler/provider or reenter this dispatcher while this closure runs.
    pub(crate) fn with_demand<R>(&self, inspect: impl FnOnce(bool) -> R) -> R {
        let ready_providers = self.ready_providers.lock();
        inspect(!ready_providers.is_empty())
    }

    /// Prepare service storage outside IRQ/spinlocked paths.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            ready_providers: SpinNoIrq::new(LinkedList::new(ReadyProviderAdapter::new())),
        })
    }

    /// Registers a provider with this dispatcher without making it ready.
    /// Allocates the persistent registration; notify() later marks it ready and
    /// links it into the ready queue. Notification and inspection do not allocate.
    pub fn register_provider(self: &Arc<Self>, payload: S) -> Arc<ProviderRegistration<S>> {
        Arc::new(ProviderRegistration {
            owner: Arc::downgrade(self),
            links: AtomicLink::new(),
            state: UnsafeCell::new(ProviderState::new()),
            detachment: ProviderDetachment::new(),
            payload,
        })
    }

    /// Retain a request in IRQ, BH or task context without calling a provider.
    /// A provider belongs to exactly this service; a mismatch is an internal bug.
    ///
    /// # Panics
    /// Panics if provider belongs to another dispatcher.
    pub fn notify(&self, registration: &Arc<ProviderRegistration<S>>) {
        self.assert_owns(registration);
        let mut ready_providers = self.ready_providers.lock();
        // SAFETY: The Weak identity pins the owner's allocation against reuse;
        // the check above proves this is its lock. No state reference escapes.
        if unsafe { &mut *registration.state.get() }.notify() {
            ready_providers.push_back(registration.clone());
        }
    }

    /// Validate a prepared capability before exposing it to a producer.
    pub(crate) fn assert_owns(&self, registration: &Arc<ProviderRegistration<S>>) {
        assert!(
            core::ptr::eq(registration.owner.as_ptr(), self),
            "foreign provider registration"
        );
    }

    /// Permanently stop selecting this provider; late notifications become no-ops.
    /// The provider's prepared durable receipt completes after selected inspection has
    /// returned its provider reference. It does NOT wait for acquired callbacks or
    /// for references still held by the publisher, and does not stop the service.
    ///
    /// Caller must arrange admission closure and accepted-work drain before using
    /// detach for queue shutdown: detaching pending demand is not cancellation.
    /// This operation never waits or allocates. Register/recheck the receipt using
    /// the ordinary Completion protocol; wait only in a suitable task context.
    ///
    /// # Panics
    /// Panics for a foreign provider or inconsistent internal membership/accounting.
    pub fn detach(&self, registration: &Arc<ProviderRegistration<S>>) {
        self.assert_owns(registration);
        let mut ready_providers = self.ready_providers.lock();
        // SAFETY: The immutable Weak owner identifies exactly this lock. State
        // access stays inside the critical section shared with notify/selection.
        let (remove_node, close_accounting) = unsafe { &mut *registration.state.get() }.detach();
        let removed = if remove_node {
            // SAFETY: Queued -> Detached under the owner's lock proves this exact
            // registration is on this list. The Arc keeps it alive and the lock excludes
            // selection/removal until this O(1) unlink completes.
            let mut cursor =
                unsafe { ready_providers.cursor_mut_from_ptr(Arc::as_ptr(registration)) };
            Some(cursor.remove().expect("queued provider must be linked"))
        } else {
            None
        };
        drop(ready_providers);
        drop(removed);
        if close_accounting {
            registration.detachment.mark_detached();
        }
    }

    /// Remove one ready registration in O(1). Inspect management only after this returns.
    pub(crate) fn begin_inspection(&self) -> Option<ProviderInspection<'_, S>> {
        let mut ready_providers = self.ready_providers.lock();
        let registration = ready_providers.pop_front()?;
        // SAFETY: Only notify/finish insert, both into the registration's unique owner.
        // Its service lock covers removal and this transition together.
        unsafe { &mut *registration.state.get() }.begin_inspection();
        let detachment = registration.detachment.clone();
        detachment.begin_inspection();
        drop(ready_providers);
        Some(ProviderInspection {
            dispatch: self,
            registration: Some(registration),
            detachment,
        })
    }
}

impl<S> ProviderInspection<'_, S> {
    /// Borrow the adapter with no service lock held. Not a callback-run API.
    pub(crate) fn adapter(&self) -> &S {
        &self.registration.as_ref().unwrap().payload
    }

    /// End this turn before invoking acquired work; retain concurrent notices
    /// even when management observed no remaining work.
    pub(crate) fn finish(mut self, remainder: ProviderRemainder) {
        self.return_registration(remainder, || {});
    }

    #[cfg(unittest)]
    pub(crate) fn finish_with_release_hook(
        mut self,
        remainder: ProviderRemainder,
        hook: impl FnOnce(),
    ) {
        self.return_registration(remainder, hook);
    }

    fn return_registration(&mut self, remainder: ProviderRemainder, before_release: impl FnOnce()) {
        let Some(registration) = self.registration.take() else {
            return;
        };
        let mut ready_providers = self.dispatch.ready_providers.lock();
        // SAFETY: This unique turn was created only by this dispatcher's locked
        // removal. Its lifetime retains the service; all state access uses this
        // same lock, including notifications while inspection was unlocked.
        let needs_requeue = unsafe { &mut *registration.state.get() }.finish_inspection(remainder);
        let retired = if needs_requeue {
            ready_providers.push_back(registration);
            None
        } else {
            Some(registration)
        };
        drop(ready_providers);
        before_release();
        // This independent control survives final provider/payload destruction.
        drop(retired);
        self.detachment.finish_inspection();
    }
}

impl<S: ExecutionProvider> ProviderDispatcher<S> {
    /// Service at most `budget` provider turns, including empty acquisitions.
    /// Uses the same CPU/category and unlocked-caller contract as run_one_turn.
    /// A BH provider must additionally serialize its local drainer.
    ///
    /// Returns whether listed demand remains at the final observation. True
    /// asks the provider for another opportunity, outside all dispatch locks.
    /// False is NOT permission to park: producers must independently request
    /// service for notifications racing this observation. No wake is issued here.
    /// The bound limits turns, not callback duration or wall-clock execution time.
    ///
    /// # Panics
    /// Propagates adapter, callback, cleanup and Waker panics; also panics on
    /// violated internal dispatch or inspection-accounting invariants.
    pub fn run_bounded_pass(&self, budget: core::num::NonZeroUsize) -> bool {
        for _ in 0..budget.get() {
            if !self.run_one_turn() {
                return false;
            }
        }
        !self.ready_providers.lock().is_empty()
    }

    /// Inspect at most one provider and consume its acquired execution, if any.
    /// Caller already owns the matching CPU/category execution context, with no
    /// conflicting locks held. This method does not establish runtime context.
    ///
    /// True means a PROVIDER TURN was serviced, not that a callback ran. An empty
    /// provider still consumes a turn so pass budgeting also bounds empty scans.
    /// False means only that the ready queue was empty at selection, not that it
    /// is safe to park or that all previously acquired work has finished.
    ///
    /// # Panics
    /// Propagates adapter, callback, cleanup and Waker panics; also panics on
    /// violated internal dispatch or inspection-accounting invariants.
    pub fn run_one_turn(&self) -> bool {
        let Some(inspection) = self.begin_inspection() else {
            return false;
        };
        let (execution, remainder) = inspection.adapter().acquire();
        inspection.finish(remainder);
        if let Some(execution) = execution {
            execution.run();
        }
        true
    }
}

impl<S> Drop for ProviderInspection<'_, S> {
    fn drop(&mut self) {
        self.return_registration(ProviderRemainder::More, || {});
    }
}
