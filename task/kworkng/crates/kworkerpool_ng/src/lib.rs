// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! CPU-bound normal and bottom-half execution services for prepared work.
//!
//! Implement [`ExecutionProvider`] and [`AcquiredExecution`] to connect queue
//! management. Start [`TaskContextServices`] after task/timer initialization, or prepare
//! [`BottomHalfServices`] before installing the corresponding softirq actions.
//! Publish demand through [`ProviderDispatcher::notify`] before invoking the
//! matching prepared notification. Provider preparation allocates; notification and
//! inspection reuse that storage. Worker growth runs in manager task context.
//!
//! These are implementation contracts, not business workqueue APIs. Integrators
//! own global registration/readiness and must drain providers before stopping the
//! services. Provider detachment is distinct from acquired callback completion.
//!
//! ```no_run
//! use core::num::NonZeroUsize;
//!
//! use ktime_types::TimeSpan;
//! use kworkerpool_ng::{
//!     AcquiredExecution, ExecutionProvider, ProviderRemainder, TaskContextFreezePolicy,
//!     TaskContextServices,
//! };
//! struct IdleSource;
//! struct Execution;
//! impl AcquiredExecution for Execution {
//!     fn run(self) {}
//! }
//! impl ExecutionProvider for IdleSource {
//!     type Execution = Execution;
//!
//!     fn acquire(&self) -> (Option<Execution>, ProviderRemainder) {
//!         (None, ProviderRemainder::Empty)
//!     }
//! }
//! // In sleepable context, after task/timer initialization on every boot CPU.
//! let services = TaskContextServices::<IdleSource>::start_with_policy(
//!     NonZeroUsize::new(2).unwrap(),
//!     TimeSpan::from_millis(100),
//!     TaskContextFreezePolicy::KeepRunning,
//! )
//! .unwrap();
//! // No providers were published, so the detached services can be stopped directly.
//! services.stop().unwrap();
//! ```

#![allow(
    clippy::expect_used,
    reason = "CG-021-no-panic-on-reachable-failure: case (b): legacy kworkerpool_ng has 12 \
              diagnostic sites, too many to judge individually in this migration; new code \
              remains reviewed"
)]
#![no_std]
#![allow(
    clippy::unwrap_used,
    reason = "CG-021-no-panic-on-reachable-failure: case (b): 19 legacy diagnostic sites need \
              individual failure-contract review; new code remains subject to the \
              no-legitimate-failure-panic rule"
)]

extern crate alloc;

// Controlled execution fixtures used by queue-core kernel integration tests.
unittest::path_mod_test!(pub mod test_support, "../ut-tests/test_support.rs");

mod bottom_half;
pub use bottom_half::{
    BottomHalfPrepareError, BottomHalfPriority, BottomHalfRunError, BottomHalfService,
    BottomHalfServices,
};

mod dispatch;
mod execution;

// Cross-crate implementation contracts; the kworkng facade does not re-export them.
pub use dispatch::ProviderBinding;
#[doc(hidden)]
pub use dispatch::{ProviderDispatcher, ProviderRegistration};
pub use execution::{AcquiredExecution, ExecutionProvider, ProviderRemainder};
mod provider_detachment;

mod provider;

mod task_context;
pub use task_context::{
    TaskContextConfig, TaskContextCpuRuntimeError, TaskContextFreezePolicy, TaskContextServices,
};
mod pool;
mod worker;
