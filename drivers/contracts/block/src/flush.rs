// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Physical flush coverage for all views and I/O paths of a disk.

use alloc::{
    boxed::Box,
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicU64, Ordering};

use intrusive_collections::{LinkedList, LinkedListAtomicLink, intrusive_adapter};
use kspin::SpinNoIrq;
use ksync::Mutex;

use crate::{Bio, BioOperation, BlockDevice, DriverError, DriverResult, completion::BioWait};

/// Snapshot of completed writes for one disk and media incarnation. Only the
/// originating disk (or another view of it) can service this target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WriteGeneration {
    diskseq: u64,
    writes: u64,
}

impl WriteGeneration {
    /// Saturated generations cannot distinguish later completions. Callers
    /// must continue to issue barriers even after a successful flush.
    pub fn is_saturated(self) -> bool {
        self.writes == u64::MAX
    }

    fn covers(self, required: Self) -> bool {
        self.diskseq == required.diskseq && !self.is_saturated() && self.writes >= required.writes
    }
}

pub(super) struct FlushQueue {
    // Only submission takes this task-context lock. Completion never acquires it.
    running: Mutex<Weak<FlushBatch>>,
    durable: AtomicU64,
}

impl FlushQueue {
    pub(super) fn new() -> Self {
        Self {
            running: Mutex::new(Weak::new()),
            durable: AtomicU64::new(0),
        }
    }

    fn is_durable(&self, target: WriteGeneration) -> bool {
        target.writes != 0
            && !target.is_saturated()
            && self.durable.load(Ordering::Acquire) >= target.writes
    }
}

pub(super) struct FlushFollower {
    link: LinkedListAtomicLink,
    pub(super) bio: Bio,
}
intrusive_adapter!(pub(super) FlushAdapter = Box<FlushFollower>: FlushFollower { link => LinkedListAtomicLink });
type Followers = LinkedList<FlushAdapter>;

pub(super) struct FlushBatch {
    through: WriteGeneration,
    // None closes admission before any user completion is called.
    followers: SpinNoIrq<Option<Followers>>,
}

impl FlushBatch {
    pub(super) fn belongs_to(&self, device: &BlockDevice) -> bool {
        self.through.diskseq == device.disk.diskseq()
    }

    fn join(&self, bio: Bio) -> Option<Bio> {
        let node = Box::new(FlushFollower {
            link: LinkedListAtomicLink::new(),
            bio,
        });
        let mut followers = self.followers.lock();
        if let Some(list) = followers.as_mut() {
            list.push_back(node);
            None
        } else {
            drop(followers);
            Some(node.bio)
        }
    }

    pub(super) fn finish(&self, queue: &FlushQueue, status: DriverResult) -> Option<Followers> {
        let mut followers = self.followers.lock();
        if status.is_ok() {
            queue
                .durable
                .fetch_max(self.through.writes, Ordering::Release);
        }
        followers.take()
    }
}

impl BlockDevice {
    /// Samples terminal write BIOs on this disk, including partially failed
    /// writes. Completion publishes this counter before invoking user callbacks.
    pub fn completed_writes(&self) -> WriteGeneration {
        let io = self.disk.io.lock();
        WriteGeneration {
            diskseq: self.disk.diskseq(),
            writes: io.write_generation,
        }
    }

    /// Waits in sleepable task context until a barrier covers this snapshot.
    /// An earlier successful flush or a covering in-flight flush may satisfy it.
    ///
    /// # Errors
    /// Returns InvalidInput for another disk or replaced media, and propagates
    /// host wait setup and device flush failures. A failed barrier is retryable.
    pub fn flush_through(self: &Arc<Self>, target: WriteGeneration) -> DriverResult {
        if self.disk.flush.is_durable(target) && self.disk.diskseq() == target.diskseq {
            return crate::completion::validate_wait_context();
        }
        let (bio, waiter) = BioWait::prepare(self.clone(), 0, BioOperation::Flush, Vec::new())
            .map_err(|(error, _)| error)?;
        self.submit_flush(bio, Some(target));
        waiter.wait().0
    }

    pub(super) fn submit_flush(&self, mut bio: Bio, required: Option<WriteGeneration>) {
        let queue = &self.disk.flush;
        let mut running = queue.running.lock();
        let through = self.completed_writes();
        let target = required.unwrap_or(through);
        if target.diskseq != through.diskseq {
            drop(running);
            bio.end_io(Err(DriverError::InvalidInput));
            return;
        }
        if required.is_some() && queue.is_durable(target) && self.disk.diskseq() == target.diskseq {
            drop(running);
            bio.end_io(Ok(()));
            return;
        }
        if let Some(batch) = running
            .upgrade()
            .filter(|batch| batch.through.covers(target))
        {
            let Some(original) = batch.join(bio) else {
                return;
            };
            bio = original;
        }
        // A newer completion needs a new physical barrier. Dispatch from the
        // submitting task: a driver's terminal callback may run in softirq.
        let batch = Arc::new(FlushBatch {
            through,
            followers: SpinNoIrq::new(Some(LinkedList::new(FlushAdapter::NEW))),
        });
        *running = Arc::downgrade(&batch);
        drop(running);
        bio.flush_batch = Some(batch);
        bio.start_accounting(0);
        self.queue.submit(bio);
    }
}

unittest::path_mod_test!(tests, "../ut-tests/flush.rs");
