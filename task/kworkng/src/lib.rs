// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Prepared ordinary and delayed work APIs with explicit ownership choices.
//!
//! See `docs/design.md` and `docs/security.md` for service and lifetime contracts.
//! Start with [`QueueConfig`] to validate CPU routing and
//! per-CPU release limits. This configuration does not create a runnable queue or
//! publish service readiness. Work storage and lifecycle operations are available;
//! [`DefaultQueue`] grants submission-only access after kernel initialization;
//! before readiness it warns and returns [`ServiceError::NotReady`].
//! For kernel-lifetime ordinary Work, prefer safe [`queue_static_work`] or
//! [`NormalQueue`]; both certify task-context callback execution and static storage.
//! For dynamically owned ordinary work, prefer [`WorkHandle`]: clones retain
//! pinned storage and last release defers drain/destruction to normal workers.
//! [`DelayedWorkHandle`] also retains the prepared timer through physical drain.
//! Borrowed dynamic Work and BH publication still use unsafe APIs.
//! [`create_queue`]
//! creates independently controlled queues after readiness. This crate does not
//! activate services on its own or replace existing system workqueues. A kernel
//! integrator must call [`runtime::init`] after provider initialization.
//!
//! The `stall-check` feature attaches named queue diagnostics to the existing
//! watchdog inspection contract. Scheduling that inspection is an integration
//! responsibility; this crate does not change the watchdog loop. Disabling it leaves
//! work execution/lifecycle unchanged. `self-wait-check` is independent.
//!
//! ```no_run
//! # fn example() -> Result<(), kworkng::QueueConfigError> {
//! use kworkng::{CpuPolicy, QueueConfig};
//! // Requires an initialized boot CPU map containing logical CPU 0.
//! let config = QueueConfig::new(&[0.into()], CpuPolicy::CurrentCpu, 1)?;
//! assert_eq!(config.max_active(), 1);
//! # Ok(())
//! # }
//! ```
//!
//! ```no_run
//! // After NG startup, prepare in sleepable context; queue from task or IRQ.
//! let work = kworkng::WorkHandle::new(|| {}).unwrap();
//! work.queue_default(None).unwrap();
//! // Task-context synchronous closure rejects future submissions by every clone.
//! work.shutdown().unwrap();
//! ```
//!
//! ```no_run
//! use core::pin::pin;
//!
//! use kworkng::{DefaultQueue, Work};
//! // After the kernel has initialized NG services, in sleepable owner context.
//! let work = pin!(Work::with_callback(|| {}));
//! // SAFETY: no other producer exists; storage survives the final drain below.
//! unsafe { DefaultQueue::Normal.queue_work(work.as_ref(), None) }.expect("ready service");
//! work.cancel_sync()
//!     .expect("sleepable owner, callback can progress");
//! ```

#![no_std]

extern crate alloc;

#[cfg(unittest)]
mod owned_tests;

mod defaults;
pub use defaults::{DefaultQueue, ServiceError};
mod queue;
pub use queue::{BottomHalfPriority, ExecutionKind, QueueCreateError, WorkQueue, create_queue};
mod normal_queue;
pub use normal_queue::{NormalQueue, queue_static_work};
mod owned;
pub use owned::HandleCreateError;
mod work_handle;
pub use work_handle::WorkHandle;
mod delayed_work_handle;
pub use delayed_work_handle::DelayedWorkHandle;

mod services;

/// Kernel startup integration, separate from ordinary queue-user APIs.
///
/// Call [`runtime::init`] once after all boot CPUs have task/timer/softirq providers and
/// before exposing work-producing drivers. This does not select NG automatically;
/// the startup integrator must exclude legacy BH action installation.
pub mod runtime {
    pub use kworkerpool_ng::{BottomHalfPrepareError, NormalRuntimeError};

    pub use crate::services::{InitError, init};
}

pub use kworkqueue_ng::{
    ArmError, CpuPolicy, DelayedFlushError, DelayedWork, DisableGuard, QueueConfig,
    QueueConfigError, SubmitError, WaitError, Work,
};
