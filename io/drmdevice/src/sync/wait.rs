// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Waiting for fences from task context.
//!
//! This is the one place a syscall parks on a completion point. It mirrors
//! `dma_fence_wait_timeout`:
//!
//! * a set that already completed returns its outcome without sleeping;
//! * otherwise the task parks until a fence of the set completes, and
//!   re-evaluates — a wake is a hint, never the answer itself;
//! * an error any fence finished with is returned as that error, so a failed
//!   producer never looks like a completed one;
//! * a signal ends an interruptible wait with [`DrmError::Interrupted`];
//! * a deadline ends it with [`DrmError::TimedOut`]. The deadline is the
//!   caller's, plus the one a producer published with
//!   [`DmaFence::set_deadline`]: a fence that carries its own deadline bounds
//!   every wait on it, exactly as a driver hints at its queue's progress.
//!
//! The wait is built on [`ktask::future::block_on_interruptible`] and
//! [`Wait`](crate::sync::dma_fence::Wait): the fence's completion sets the
//! waiter's waker, which ends the parked future.

use core::{
    future::{Future, IntoFuture, poll_fn},
    pin::pin,
    task::Poll,
};

use khal::time::monotonic_time;
use ktask::future::{block_on_interruptible, timeout_at};
use ktime_types::MonotonicInstant;

use super::{
    dma_fence::Wait,
    fence_list::{FenceList, first_error, is_signaled},
};
use crate::{model::error::DrmError, prelude::*};

/// Waits until every fence of `fences` completed successfully.
///
/// # Errors
///
/// Returns the first fence error, [`DrmError::TimedOut`] when a deadline of
/// the set expires, or [`DrmError::Interrupted`] when a signal ends the wait.
pub(crate) fn wait_for_fences(fences: &Arc<FenceList>) -> DrmResult<()> {
    if is_signaled(fences) {
        return Ok(());
    }
    let deadline = fences
        .fences()
        .iter()
        .filter_map(|fence| fence.deadline())
        .min();
    let wait = Wait::new();
    match block_on_with_deadline(
        poll_fn(|cx| match wait.outcome(fences, cx.waker()) {
            Some(0) => Poll::Ready(Ok(())),
            Some(error) => Poll::Ready(Err(DrmError::from_fence(error))),
            None => Poll::Pending,
        }),
        deadline,
    ) {
        // A signal ends the wait unless the set completed while it ran.
        Err(_interrupted) => {
            if is_signaled(fences) {
                Ok(())
            } else {
                Err(DrmError::Interrupted)
            }
        }
        Ok(result) => result,
    }
}

/// Runs `future` until it completes, a signal ends it, or `deadline` passes.
///
/// A bounded wait checks its absolute deadline before polling the operation.
/// The task runtime wakes it on expiry or interruption.
///
/// # Errors
///
/// Returns the runtime's `Interrupted` for a signal, and [`DrmError::TimedOut`]
/// as the future's output type when the deadline expired; the future itself
/// never observes the timeout.
pub(crate) fn block_on_with_deadline<F>(
    future: F,
    deadline: Option<MonotonicInstant>,
) -> Result<F::Output, ktask::future::Interrupted>
where
    F: IntoFuture<Output = DrmResult<()>>,
{
    let Some(at) = deadline else {
        return block_on_interruptible(future);
    };
    let mut inner = pin!(future.into_future());
    let operation = poll_fn(|cx| {
        // timeout_at polls the operation first. DRM gives an elapsed deadline
        // precedence even when the fence became ready before this repoll.
        if monotonic_time() >= at {
            Poll::Ready(Err(DrmError::TimedOut))
        } else {
            inner.as_mut().poll(cx)
        }
    });
    block_on_interruptible(timeout_at(Some(at), operation))
        .map(|result| result.unwrap_or(Err(DrmError::TimedOut)))
}

/// Reports whether any fence of `fences` failed, without waiting.
///
/// # Errors
///
/// Returns the first fence error.
pub(crate) fn check_error(fences: &FenceList) -> DrmResult<()> {
    match first_error(fences) {
        0 => Ok(()),
        error => Err(DrmError::from_fence(error)),
    }
}
