// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Deterministic dispatch and completion ordering with an asynchronous backend.

use alloc::{boxed::Box, sync::Arc, vec, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};

use kspin::SpinNoIrq;
use ksync::Mutex;
use unittest::def_test;

use crate::{
    Bio, BioOperation, BioOperations, BlockDevice, BlockDeviceOperations, DriverError,
    DriverResult, Gendisk,
};

struct HeldBios {
    pending: Mutex<Vec<Bio>>,
    reject: AtomicBool,
}

impl BlockDeviceOperations for HeldBios {
    fn num_blocks(&self) -> u64 {
        8
    }

    fn block_size(&self) -> usize {
        512
    }
}

impl BioOperations for HeldBios {
    fn submit_bio(&self, bio: Bio) {
        if self.reject.load(Ordering::Acquire) {
            bio.end_io(Err(DriverError::Io));
        } else {
            self.pending.lock().push(bio);
        }
    }
}

impl HeldBios {
    #[expect(
        clippy::allow_attributes,
        reason = "CG-024-lint-exceptions: Dylint lint is unknown to ordinary Clippy"
    )]
    #[allow(
        unknown_lints,
        std_box_in_kernel_tests,
        reason = "CG-049-no-std-box-in-kernel-tests: Gendisk::alloc takes ownership of Box<dyn BioOperations> for direct BIO dispatch"
    )]
    fn disk() -> (Arc<Self>, Arc<BlockDevice>) {
        let backend = Arc::new(Self {
            pending: Mutex::new(Vec::new()),
            reject: AtomicBool::new(false),
        });
        let disk = Gendisk::alloc("flush-test".into(), 8, 0, 1, Box::new(backend.clone())).unwrap();
        (backend, disk.part0())
    }

    fn finish(&self, index: usize, status: DriverResult) {
        let bio = self.pending.lock().remove(index);
        bio.end_io(status);
    }
}

fn submit(
    disk: &Arc<BlockDevice>,
    operation: BioOperation,
) -> Arc<SpinNoIrq<Option<DriverResult>>> {
    let result = Arc::new(SpinNoIrq::new(None));
    let observed = result.clone();
    let vectors = if operation == BioOperation::Write {
        vec![crate::tests::zeroed_bio_vec(disk.block_size())]
    } else {
        Vec::new()
    };
    disk.submit_bio(Bio::new(
        disk.clone(),
        0,
        operation,
        vectors,
        move |status, _| {
            assert!(observed.lock().replace(status).is_none());
        },
    ));
    result
}

#[def_test]
fn flush_batches_follow_write_completion_and_keep_independent_results() {
    let (backend, disk) = HeldBios::disk();
    let write = submit(&disk, BioOperation::Write);
    let older = submit(&disk, BioOperation::Flush);
    let older_peer = submit(&disk, BioOperation::Flush);
    assert_eq!(backend.pending.lock().len(), 2);
    backend.finish(0, Ok(()));
    assert_eq!(*write.lock(), Some(Ok(())));
    let target = disk.completed_writes();
    let newer = submit(&disk, BioOperation::Flush);
    let newer_peer = submit(&disk, BioOperation::Flush);
    assert_eq!(backend.pending.lock().len(), 2);
    backend.finish(1, Ok(()));
    assert_eq!(*newer.lock(), Some(Ok(())));
    assert_eq!(*newer_peer.lock(), Some(Ok(())));
    assert!(older.lock().is_none() && older_peer.lock().is_none());
    backend.finish(0, Err(DriverError::Io));
    assert_eq!(*older.lock(), Some(Err(DriverError::Io)));
    assert_eq!(*older_peer.lock(), Some(Err(DriverError::Io)));
    assert_eq!(disk.io_stats().flush_ios, 2);
    backend.reject.store(true, Ordering::Release);
    assert_eq!(disk.flush_through(target), Ok(()));
    backend.reject.store(false, Ordering::Release);
    // An unqualified barrier still reaches the device after the group is gone.
    let explicit = submit(&disk, BioOperation::Flush);
    assert_eq!(backend.pending.lock().len(), 1);
    backend.finish(0, Ok(()));
    assert_eq!(*explicit.lock(), Some(Ok(())));
}

#[def_test]
fn flush_target_is_bound_to_media_and_failed_writes_split_batches() {
    let (backend, disk) = HeldBios::disk();
    let (other_backend, other) = HeldBios::disk();
    let older = submit(&disk, BioOperation::Flush);
    let before = disk.completed_writes();
    let write = submit(&disk, BioOperation::Write);
    backend.finish(1, Err(DriverError::Io));
    assert_eq!(*write.lock(), Some(Err(DriverError::Io)));
    let after = disk.completed_writes();
    assert_ne!(before, after);
    let newer = submit(&disk, BioOperation::Flush);
    assert_eq!(backend.pending.lock().len(), 2);
    backend.finish(0, Ok(()));
    backend.finish(0, Ok(()));
    assert_eq!(*older.lock(), Some(Ok(())));
    assert_eq!(*newer.lock(), Some(Ok(())));
    other_backend.reject.store(true, Ordering::Release);
    assert_eq!(other.flush_through(after), Err(DriverError::InvalidInput));
    let old_media = submit(&disk, BioOperation::Flush);
    disk.disk().inc_diskseq();
    let new_media = submit(&disk, BioOperation::Flush);
    assert_eq!(backend.pending.lock().len(), 2);
    backend.finish(0, Ok(()));
    assert_eq!(*old_media.lock(), Some(Err(DriverError::InvalidInput)));
    assert!(new_media.lock().is_none());
    backend.reject.store(true, Ordering::Release);
    assert_eq!(disk.flush_through(after), Err(DriverError::InvalidInput));
    backend.finish(0, Ok(()));
    assert_eq!(*new_media.lock(), Some(Ok(())));
}

#[def_test]
fn saturated_write_generations_always_issue_separate_barriers() {
    let (backend, disk) = HeldBios::disk();
    disk.disk().io.lock().write_generation = u64::MAX - 1;
    let write = submit(&disk, BioOperation::Write);
    backend.finish(0, Ok(()));
    assert_eq!(*write.lock(), Some(Ok(())));
    assert!(disk.completed_writes().is_saturated());
    let first = submit(&disk, BioOperation::Flush);
    let second = submit(&disk, BioOperation::Flush);
    assert_eq!(backend.pending.lock().len(), 2);
    backend.finish(0, Ok(()));
    backend.finish(0, Ok(()));
    assert_eq!(*first.lock(), Some(Ok(())));
    assert_eq!(*second.lock(), Some(Ok(())));
    backend.reject.store(true, Ordering::Release);
    assert_eq!(
        disk.flush_through(disk.completed_writes()),
        Err(DriverError::Io)
    );
}

#[def_test]
fn flush_success_cannot_acknowledge_writes_completed_after_dispatch() {
    let (backend, disk) = HeldBios::disk();
    let older = submit(&disk, BioOperation::Flush);
    let write = submit(&disk, BioOperation::Write);
    backend.finish(1, Ok(()));
    let later = disk.completed_writes();
    backend.finish(0, Ok(()));
    assert_eq!(*write.lock(), Some(Ok(())));
    assert_eq!(*older.lock(), Some(Ok(())));

    backend.reject.store(true, Ordering::Release);
    assert_eq!(disk.flush_through(later), Err(DriverError::Io));
    assert_eq!(disk.flush_through(later), Err(DriverError::Io));
    assert_eq!(disk.io_stats().flush_ios, 3);
}
