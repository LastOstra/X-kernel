// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Component-level throughput benchmark for KExt4.
//!
//! Every measurement prints one CSV row with the seven fields shared by the
//! rsext4 and ext4_rs host benches:
//!
//! ```text
//! implementation,workload,block_size_bytes,size_bytes,round,elapsed_s,throughput_mib_s
//! ```
//!
//! Run only this module from the repository root:
//!
//! ```text
//! make UNITTEST=y UNITTEST_CRATE=kext4::bench run
//! ```
//!
//! # How this differs from the two host benches
//!
//! The numbers are only comparable once these three gaps are stated next to
//! them:
//!
//! 1. rsext4 and ext4_rs run as host user-space programs on the host CPU.
//!    This module runs inside the kernel under QEMU. The harness requests KVM
//!    (`ACCEL=y`), but xkmake silently falls back to TCG when `/dev/kvm` is not
//!    visible to the invoking shell. Under TCG QEMU translates every
//!    instruction, which multiplies the measured elapsed time without changing
//!    the amount of work performed. `test/run-kext4.sh` prints which
//!    accelerator actually took effect, so a result set can be attributed.
//! 2. This is the component path: a synthetic superblock and bitmaps build an
//!    8 MiB in-memory filesystem, and the benchmark writes to an allocated
//!    inode directly. It skips `mount`, the root inode, and namei, which the
//!    host benches exercise through `mkfs` + `mount` + `open`.
//! 3. The read workload cannot remount, so it drops KExt4's metadata block
//!    cache and reloads the inode instead. The host benches remount or reopen,
//!    which also discards filesystem-private state this module keeps.
//!
//! The installed test journal has no revoke feature, so each commit runs its
//! checkpoint synchronously. That is the conservative direction: it charges
//! KExt4 more journal work per write than a revoke-capable production journal
//! would.
//!
//! The write side reports two groups so the journal cost can be isolated.
//! `write` creates and extends the file, so every chunk allocates blocks and
//! commits a journaled metadata transaction followed by a synchronous
//! checkpoint. `overwrite` first allocates the whole file untimed, then times
//! `DataOnly` overwrites of already-`MAPPED` blocks, which take the
//! journal-free ordered-writeback branch. The two groups share the same
//! payload, block sizes, and filesystem; their difference is the per-chunk
//! journal plus checkpoint cost. `overwrite` is also the group that is
//! workload-comparable to the journal-off rsext4 and ext4_rs benches.

use alloc::{vec, vec::Vec};

use unittest::def_test;

use crate::{
    Ext4SyncIntent, Ext4Timestamp,
    superblock::test_fixtures::{
        TEST_BLOCK_SIZE, allocate_checkpointed_regular_inode, install_test_internal_journal,
        journal_allocator_test_filesystem,
    },
};

/// File data written and then read back by one measurement.
const PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// I/O sizes on the ladder shared with the rsext4 and ext4_rs benches.
const BLOCK_SIZES: [usize; 4] = [4 * 1024, 16 * 1024, 64 * 1024, 128 * 1024];

/// Repeats of each (workload, block size) pair.
const ROUNDS: usize = 3;

/// Free blocks advertised by the synthetic bitmap.
///
/// `journal_allocator_test_filesystem` only clears bits outside the journal
/// region, which caps this value at 1018. The payload needs 512 blocks, so
/// 900 leaves room for allocator metadata and extent-tree blocks.
const FREE_BLOCKS: u32 = 900;

/// Marks bits 0..6 used so blocks 6 and 7 are the first allocatable ones.
const BLOCK_BITMAP_FIRST_BYTE: u8 = 0b0011_1111;

/// Journal sequence installed on every freshly built filesystem.
const JOURNAL_SEQUENCE: u32 = 9_001;

/// Wall-clock seconds reported as the write timestamp.
const TIMESTAMP_SECONDS: i64 = 1_700_000_000;

/// One MiB, used to convert bytes per second into MiB per second.
const MIB: u128 = 1024 * 1024;

/// Nanoseconds per second.
const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// Builds the file data once per test so generation stays outside timing.
///
/// Each filesystem block starts with its own block index so a read that
/// returns the right content at the wrong offset still fails verification.
fn make_payload(len: usize) -> Vec<u8> {
    let mut data = vec![0u8; len];
    for (index, chunk) in data.chunks_mut(TEST_BLOCK_SIZE).enumerate() {
        let index = u64::try_from(index).expect("payload block index exceeds u64");
        chunk[..8].copy_from_slice(&index.to_le_bytes());
        for (offset, byte) in chunk[8..].iter_mut().enumerate() {
            *byte = (offset & 0xff) as u8;
        }
    }
    data
}

/// Builds a synthetic filesystem plus one checkpointed regular-file inode.
///
/// The returned `Arc<TestDevice>` from the fixture is dropped here on purpose:
/// the device stays alive through the clone the filesystem holds.
fn bench_filesystem() -> (crate::Ext4SbInfo, crate::Ext4Inode) {
    let (mut filesystem, _device) =
        journal_allocator_test_filesystem(FREE_BLOCKS, BLOCK_BITMAP_FIRST_BYTE);
    let inode = allocate_checkpointed_regular_inode(&mut filesystem);
    install_test_internal_journal(&mut filesystem, JOURNAL_SEQUENCE);
    (filesystem, inode)
}

/// Appends `payload` to `inode` in `block_size` chunks.
///
/// The preallocation budget is zero so each chunk allocates only its own dirty
/// blocks. The default budget would leave an unwritten tail that raises
/// `disk_size` above the visible size, and the next chunk would then be
/// rejected as an unallocated write.
fn write_payload(
    filesystem: &mut crate::Ext4SbInfo,
    inode: &crate::Ext4Inode,
    payload: &[u8],
    block_size: usize,
) {
    let timestamp = Ext4Timestamp::new(TIMESTAMP_SECONDS, 0);
    let mut written = 0usize;
    for chunk in payload.chunks(block_size) {
        let offset = written as u64;
        written += chunk.len();
        let visible_size = written as u64;
        inode.set_size(visible_size);
        let committed = filesystem
            .writeback_ordered_at_with_prealloc_budget(
                inode,
                offset,
                chunk,
                visible_size,
                timestamp,
                Ext4SyncIntent::DataOnly,
                0,
            )
            .expect("ordered writeback failed");
        assert_eq!(committed, chunk.len(), "short write at offset {offset}");
    }
    filesystem
        .sync_filesystem()
        .expect("sync_filesystem failed");
}

/// Verifies the whole file by reading it back in filesystem-block chunks.
///
/// Kept outside the timed windows so the comparison cost is charged to neither
/// workload, matching the host benches.
fn verify_payload(
    filesystem: &crate::Ext4SbInfo,
    inode: &crate::Ext4Inode,
    payload: &[u8],
    context: &str,
) {
    let mut buffer = vec![0u8; TEST_BLOCK_SIZE];
    for (index, expected) in payload.chunks(TEST_BLOCK_SIZE).enumerate() {
        let offset = (index * TEST_BLOCK_SIZE) as u64;
        let got = filesystem
            .read_at(inode, offset, &mut buffer[..expected.len()])
            .unwrap_or_else(|error| panic!("{context}: read at offset {offset} failed: {error:?}"));
        assert_eq!(
            got,
            expected.len(),
            "{context}: short read at offset {offset}"
        );
        assert_eq!(
            &buffer[..got],
            expected,
            "{context}: data mismatch at offset {offset}"
        );
    }
}

/// Drops cached metadata blocks and reloads the inode from the device.
///
/// This is the closest available equivalent of the host benches' remount: the
/// read workload then rebuilds the extent path and re-reads data blocks from
/// the device instead of reusing in-memory state.
fn cold_read_inode(filesystem: &crate::Ext4SbInfo, inode: &crate::Ext4Inode) -> crate::Ext4Inode {
    filesystem.metadata_io.invalidate_all();
    inode.invalidate_extent_status();
    filesystem
        .internal_iget(inode.number())
        .expect("reload of the benchmark inode failed")
}

/// Splits nanoseconds into whole seconds and the microsecond remainder.
fn split_seconds(elapsed_ns: u64) -> (u64, u64) {
    let nanos = u128::from(elapsed_ns);
    let seconds = nanos / NANOS_PER_SECOND;
    let micros = (nanos % NANOS_PER_SECOND) / 1_000;
    (seconds as u64, micros as u64)
}

/// Throughput in thousandths of a MiB per second.
///
/// Integer arithmetic keeps the CSV output identical across builds; the kernel
/// has no reason to pull in float formatting for a report line.
fn throughput_milli_mib_s(size_bytes: usize, elapsed_ns: u64) -> u128 {
    if elapsed_ns == 0 {
        return 0;
    }
    let bytes = u128::try_from(size_bytes).expect("payload size exceeds u128");
    let nanos = u128::from(elapsed_ns);
    bytes * NANOS_PER_SECOND * 1_000 / (MIB * nanos)
}

fn print_csv_row(workload: &str, block_size: usize, round: usize, elapsed_ns: u64) {
    let (seconds, micros) = split_seconds(elapsed_ns);
    let throughput = throughput_milli_mib_s(PAYLOAD_BYTES, elapsed_ns);
    unittest::ktest_println!(
        "kext4,{workload},{block_size},{},{round},{}.{:06},{}.{:03}",
        PAYLOAD_BYTES,
        seconds,
        micros,
        throughput / 1_000,
        throughput % 1_000
    );
}

/// Runs `ROUNDS` write measurements at one I/O size and prints their rows.
fn write_matrix(block_size: usize) {
    let payload = make_payload(PAYLOAD_BYTES);
    for round in 1..=ROUNDS {
        let (mut filesystem, inode) = bench_filesystem();

        let start_ns = ktask::monotonic_time().as_nanos_u64_saturating();
        write_payload(&mut filesystem, &inode, &payload, block_size);
        let end_ns = ktask::monotonic_time().as_nanos_u64_saturating();

        verify_payload(&filesystem, &inode, &payload, "write");
        print_csv_row("write", block_size, round, end_ns.saturating_sub(start_ns));
    }
}

/// Runs `ROUNDS` journal-free overwrite measurements at one I/O size.
///
/// The untimed [`write_payload`] allocates every block through the journaled
/// create+extend path. The inode is then reloaded to pick up the committed disk
/// size while keeping caches warm, so the timed loop measures the write path
/// rather than a cold extent rebuild. Each timed chunk overwrites an
/// already-`MAPPED` block with `DataOnly`, which takes the journal-free
/// ordered-writeback branch. The difference against [`write_matrix`] is the
/// per-chunk journal plus synchronous-checkpoint cost.
fn overwrite_matrix(block_size: usize) {
    let payload = make_payload(PAYLOAD_BYTES);
    for round in 1..=ROUNDS {
        let (mut filesystem, inode) = bench_filesystem();
        // Untimed: allocate every block so the timed loop only overwrites.
        write_payload(&mut filesystem, &inode, &payload, block_size);
        let inode = filesystem
            .internal_iget(inode.number())
            .expect("reload of the benchmark inode failed");
        // Every block must already be allocated: a shorter disk size would push
        // the timed chunks back onto the journaled allocate-and-extend path.
        assert_eq!(
            inode.disk_size(),
            PAYLOAD_BYTES as u64,
            "preallocation left the file short"
        );

        let timestamp = Ext4Timestamp::new(TIMESTAMP_SECONDS, 0);
        let visible_size = PAYLOAD_BYTES as u64;
        let start_ns = ktask::monotonic_time().as_nanos_u64_saturating();
        let mut offset = 0u64;
        for chunk in payload.chunks(block_size) {
            let committed = filesystem
                .writeback_ordered_at(
                    &inode,
                    offset,
                    chunk,
                    visible_size,
                    timestamp,
                    Ext4SyncIntent::DataOnly,
                )
                .expect("journal-free overwrite failed");
            assert_eq!(committed, chunk.len(), "short overwrite at offset {offset}");
            offset += committed as u64;
        }
        filesystem
            .sync_filesystem()
            .expect("sync_filesystem failed");
        let end_ns = ktask::monotonic_time().as_nanos_u64_saturating();

        verify_payload(&filesystem, &inode, &payload, "overwrite");
        print_csv_row(
            "overwrite",
            block_size,
            round,
            end_ns.saturating_sub(start_ns),
        );
    }
}

/// Runs `ROUNDS` read measurements at one I/O size and prints their rows.
///
/// The setup write is not timed; only the cold-cache read loop is.
fn read_matrix(block_size: usize) {
    let payload = make_payload(PAYLOAD_BYTES);
    for round in 1..=ROUNDS {
        let (mut filesystem, inode) = bench_filesystem();
        write_payload(&mut filesystem, &inode, &payload, block_size);

        let inode = cold_read_inode(&filesystem, &inode);
        let mut read_back = vec![0u8; PAYLOAD_BYTES];

        let start_ns = ktask::monotonic_time().as_nanos_u64_saturating();
        let mut offset = 0usize;
        for chunk in read_back.chunks_mut(block_size) {
            let got = filesystem
                .read_at(&inode, offset as u64, chunk)
                .expect("timed read failed");
            assert_eq!(got, chunk.len(), "short read at offset {offset}");
            offset += got;
        }
        let end_ns = ktask::monotonic_time().as_nanos_u64_saturating();

        assert_eq!(offset, PAYLOAD_BYTES, "read covered the wrong byte count");
        assert_eq!(read_back, payload, "read data does not match written data");
        print_csv_row("read", block_size, round, end_ns.saturating_sub(start_ns));
    }
}

#[def_test(serial)]
fn bench_write_4kib() {
    write_matrix(BLOCK_SIZES[0]);
}

#[def_test(serial)]
fn bench_write_16kib() {
    write_matrix(BLOCK_SIZES[1]);
}

#[def_test(serial)]
fn bench_write_64kib() {
    write_matrix(BLOCK_SIZES[2]);
}

#[def_test(serial)]
fn bench_write_128kib() {
    write_matrix(BLOCK_SIZES[3]);
}

#[def_test(serial)]
fn bench_overwrite_4kib() {
    overwrite_matrix(BLOCK_SIZES[0]);
}

#[def_test(serial)]
fn bench_overwrite_16kib() {
    overwrite_matrix(BLOCK_SIZES[1]);
}

#[def_test(serial)]
fn bench_overwrite_64kib() {
    overwrite_matrix(BLOCK_SIZES[2]);
}

#[def_test(serial)]
fn bench_overwrite_128kib() {
    overwrite_matrix(BLOCK_SIZES[3]);
}

#[def_test(serial)]
fn bench_read_4kib() {
    read_matrix(BLOCK_SIZES[0]);
}

#[def_test(serial)]
fn bench_read_16kib() {
    read_matrix(BLOCK_SIZES[1]);
}

#[def_test(serial)]
fn bench_read_64kib() {
    read_matrix(BLOCK_SIZES[2]);
}

#[def_test(serial)]
fn bench_read_128kib() {
    read_matrix(BLOCK_SIZES[3]);
}
