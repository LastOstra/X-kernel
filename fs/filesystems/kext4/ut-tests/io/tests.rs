// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::vec::Vec;

use block::{Device, DeviceKind, DriverError, DriverResult};
use unittest::def_test;

use super::*;
use crate::sync::Mutex;

const DEVICE_BLOCK_SIZE: usize = 512;

struct MemoryBlockDevice {
    bytes: Mutex<Vec<u8>>,
    write_lengths: Mutex<Vec<usize>>,
    is_flushed: Mutex<bool>,
}

impl MemoryBlockDevice {
    fn new(device_blocks: usize) -> Self {
        Self {
            bytes: Mutex::new(vec![0; device_blocks * DEVICE_BLOCK_SIZE]),
            write_lengths: Mutex::new(Vec::new()),
            is_flushed: Mutex::new(false),
        }
    }
}

impl Device for MemoryBlockDevice {
    fn name(&self) -> &str {
        "kext4-memory-block-device"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Block
    }
}

impl BlockDeviceOperations for MemoryBlockDevice {
    fn num_blocks(&self) -> u64 {
        (self.bytes.lock().len() / DEVICE_BLOCK_SIZE) as u64
    }

    fn block_size(&self) -> usize {
        DEVICE_BLOCK_SIZE
    }
}
impl MemoryBlockDevice {
    fn read_block(&self, block_id: u64, output: &mut [u8]) -> DriverResult {
        let start = usize::try_from(block_id)
            .map_err(|_| DriverError::InvalidInput)?
            .checked_mul(DEVICE_BLOCK_SIZE)
            .ok_or(DriverError::InvalidInput)?;
        let end = start
            .checked_add(output.len())
            .ok_or(DriverError::InvalidInput)?;
        output.copy_from_slice(
            self.bytes
                .lock()
                .get(start..end)
                .ok_or(DriverError::InvalidInput)?,
        );
        Ok(())
    }

    fn write_block(&self, block_id: u64, input: &[u8]) -> DriverResult {
        self.write_lengths.lock().push(input.len());
        let start = usize::try_from(block_id)
            .map_err(|_| DriverError::InvalidInput)?
            .checked_mul(DEVICE_BLOCK_SIZE)
            .ok_or(DriverError::InvalidInput)?;
        let end = start
            .checked_add(input.len())
            .ok_or(DriverError::InvalidInput)?;
        self.bytes
            .lock()
            .get_mut(start..end)
            .ok_or(DriverError::InvalidInput)?
            .copy_from_slice(input);
        Ok(())
    }

    fn flush(&self) -> DriverResult {
        *self.is_flushed.lock() = true;
        Ok(())
    }
}

impl block::BioOperations for MemoryBlockDevice {
    fn submit_bio(&self, mut bio: block::Bio) {
        let block_id = bio.sector() / (block::BlockDeviceOperations::block_size(self) as u64 / 512);
        let result = match bio.operation() {
            block::BioOperation::Read => {
                bio.read_contiguous(|bytes| self.read_block(block_id, bytes))
            }
            block::BioOperation::Write => {
                bio.write_contiguous(|bytes| self.write_block(block_id, bytes))
            }
            block::BioOperation::Flush => self.flush(),
        };
        bio.end_io(result);
    }
}

#[def_test]
fn writes_filesystem_blocks_through_device_block_mapping() {
    let device = Arc::new(MemoryBlockDevice::new(8));
    let filesystem =
        FilesystemDevice::open(crate::io::test_block_device(device.clone()), 1024, 4).unwrap();
    let input = vec![0x5a; 1024];

    filesystem
        .write_contiguous_blocks(FilesystemBlock::new(2), 1, &input)
        .unwrap();

    let bytes = device.bytes.lock();
    assert_eq!(&bytes[2048..3072], input.as_slice());
    assert_eq!(device.write_lengths.lock().as_slice(), &[1024]);
}

#[def_test]
fn rejects_partial_contiguous_filesystem_block_write() {
    let device = Arc::new(MemoryBlockDevice::new(8));
    let filesystem = FilesystemDevice::open(crate::io::test_block_device(device), 1024, 4).unwrap();

    assert_eq!(
        filesystem.write_contiguous_blocks(FilesystemBlock::new(1), 1, &[0; 512]),
        Err(Ext4Error::InvalidBufferLength {
            expected: 1024,
            actual: 512,
        })
    );
}

#[def_test]
fn replay_writer_writes_one_block_and_flushes() {
    let device = Arc::new(MemoryBlockDevice::new(8));
    let filesystem =
        FilesystemDevice::open(crate::io::test_block_device(device.clone()), 1024, 4).unwrap();
    let input = vec![0xa5; 1024];

    filesystem
        .write_replay_block(JournalTargetBlock::new(1), &input)
        .unwrap();
    filesystem.flush_replay().unwrap();

    let bytes = device.bytes.lock();
    assert_eq!(&bytes[1024..2048], input.as_slice());
    assert!(*device.is_flushed.lock());
}

#[def_test]
fn filesystem_bounds_and_live_media_bounds_have_distinct_owners() {
    let backend = Arc::new(MemoryBlockDevice::new(16));
    let device = test_block_device(backend.clone());
    let filesystem = FilesystemDevice::open(device.clone(), 1024, 4).unwrap();
    assert_eq!(
        filesystem.write_contiguous_blocks(FilesystemBlock::new(4), 1, &[0; 1024]),
        Err(Ext4Error::OutOfBounds)
    );
    assert!(backend.write_lengths.lock().is_empty());
    device.set_capacity(2).unwrap();
    assert_eq!(
        filesystem.write_contiguous_blocks(FilesystemBlock::new(1), 1, &[0; 1024]),
        Err(Ext4Error::Device(DriverError::InvalidInput))
    );
    assert!(backend.write_lengths.lock().is_empty());
    let mut output = [0; 1024];
    assert_eq!(
        filesystem.read_blocks(FilesystemBlock::new(1), 1, &mut output),
        Err(Ext4Error::Device(DriverError::InvalidInput))
    );
}

#[def_test]
fn in_flight_data_waiters_share_the_barrier_result() {
    use crate::superblock::test_fixtures::TestDevice;

    for fail_flush in [false, true] {
        let backend = Arc::new(TestDevice::new(vec![0; 4096]));
        let filesystem = Arc::new(
            FilesystemDevice::open(test_block_device(backend.clone()), 4096, 1).unwrap(),
        );
        filesystem.write_contiguous_blocks(FilesystemBlock::new(0), 1, &[0; 4096]).unwrap();
        let generation = filesystem.completed_writes();
        backend.set_holds_io(true);
        if fail_flush {
            backend.fail_flush_at(1);
        }
        let leader_result = Arc::new(Mutex::new(None));
        let leader = {
            let filesystem = filesystem.clone();
            let result = leader_result.clone();
            ktask::spawn(move || *result.lock() = Some(filesystem.flush()))
        };
        let timeout = ktime_types::TimeSpan::from_secs(30);
        let did_park = !backend.wait_for_park(timeout);
        let finished = Arc::new(ktask::WaitQueue::new());
        let mut peers = Vec::new();
        for _ in 0..2 {
            let result = Arc::new(Mutex::new(None));
            let task = {
                let filesystem = filesystem.clone();
                let finished = finished.clone();
                let result = result.clone();
                ktask::spawn(move || {
                    let outcome = filesystem.flush_data(generation);
                    *result.lock() = Some(outcome);
                    finished.notify_all(false);
                })
            };
            peers.push((task, result));
        }
        // Both peers must sleep on the original physical request. A duplicate
        // device submission or an early return cannot satisfy this condition.
        let deadline = ktask::monotonic_time() + timeout;
        let joined = loop {
            if peers.iter().all(|(task, _)| task.state().is_blocked())
            {
                break true;
            }
            if ktask::monotonic_time() >= deadline || backend.held_io_ops() > 1 {
                break false;
            }
            ktask::yield_now();
        };
        backend.set_holds_io(false);
        leader.join();
        let timed_out = finished.wait_timeout_until(timeout, || {
            peers.iter().all(|(_, result)| result.lock().is_some())
        });
        assert!(!timed_out, "every joined waiter must observe the barrier result");
        let expected = if fail_flush {
            Err(Ext4Error::Device(DriverError::Io))
        } else {
            Ok(())
        };
        assert_eq!(*leader_result.lock(), Some(expected));
        for (peer, result) in peers {
            peer.join();
            assert_eq!(*result.lock(), Some(expected));
        }
        assert!(did_park && joined && !timed_out);
        assert_eq!(backend.flush_count(), 1);
        filesystem.flush_data(generation).unwrap();
        assert_eq!(backend.flush_count(), if fail_flush { 2 } else { 1 });
    }
}

#[def_test]
fn replay_barrier_covers_a_separate_filesystem_view_on_the_disk() {
    use crate::superblock::test_fixtures::TestDevice;
    let backend = Arc::new(TestDevice::new(vec![0; 4096]));
    let block = test_block_device(backend.clone());
    let first = FilesystemDevice::open(block.clone(), 4096, 1).unwrap();
    let second = FilesystemDevice::open(block, 4096, 1).unwrap();
    first
        .write_contiguous_blocks(FilesystemBlock::new(0), 1, &[7; 4096])
        .unwrap();
    let target = first.completed_writes();
    second.flush_replay().unwrap();
    first.flush_data(target).unwrap();
    assert_eq!(backend.flush_count(), 1);
    first
        .write_contiguous_blocks(FilesystemBlock::new(0), 1, &[8; 4096])
        .unwrap();
    first.flush_data(first.completed_writes()).unwrap();
    assert_eq!(backend.flush_count(), 2);
}
