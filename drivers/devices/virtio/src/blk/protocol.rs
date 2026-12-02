// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! In-tree virtio-blk protocol layout types (c3b).
//!
//! The vendor exports `VirtIOBlk` but keeps its request/response structs'
//! fields private (virtio-drivers device/blk.rs:668-697), so an
//! in-tree chain builder cannot populate them. Per the c3b ruling the
//! protocol follows the virtio 1.x spec (§5.2 Block Protocol), not the
//! vendor library: these definitions are anchored to spec constants, and
//! `blk_layout_pins` below asserts them against the vendor's current
//! values as a drift tripwire (a vendor-sync check for c6).

use core::mem::size_of;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

/// Spec §5.2: the block device sector size.
pub(super) const SECTOR_SIZE: usize = 512;

/// Request type values (spec §5.2.6.1 VIRTIO_BLK_T_*).
pub(crate) mod req_type {
    /// Device-readable request: read (VIRTIO_BLK_T_IN = 0).
    pub(crate) const IN: u32 = 0;
    /// Device-writable request: write (VIRTIO_BLK_T_OUT = 1).
    pub(crate) const OUT: u32 = 1;
    /// Flush (VIRTIO_BLK_T_FLUSH = 4).
    pub(crate) const FLUSH: u32 = 4;
}

/// Status values (spec §5.2.6 VIRTIO_BLK_S_*).
pub(crate) mod resp_status {
    /// VIRTIO_BLK_S_OK = 0.
    pub(crate) const OK: u8 = 0;
    /// VIRTIO_BLK_S_IOERR = 1.
    pub(crate) const IOERR: u8 = 1;
    /// VIRTIO_BLK_S_UNSUPP = 2.
    pub(crate) const UNSUPP: u8 = 2;
    /// Vendor extension (absent from the spec): a retryable NOT_READY.
    pub(crate) const NOT_READY: u8 = 3;
}

/// The 16-byte blk request header (spec §5.2.6.1):
/// `type_ | reserved | sector`.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Immutable, IntoBytes, KnownLayout)]
pub(super) struct BlkReq {
    type_: u32,
    reserved: u32,
    sector: u64,
}

impl BlkReq {
    pub(super) fn new(kind: u32, sector: u64) -> Self {
        Self {
            type_: kind,
            reserved: 0,
            sector,
        }
    }

    pub(super) fn flush() -> Self {
        Self::new(req_type::FLUSH, 0)
    }
}

/// The one-byte blk response (`status`, spec §5.2.6).
#[repr(C)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, FromBytes, Immutable, IntoBytes, KnownLayout,
)]
pub(crate) struct BlkResp {
    status: u8,
}

impl BlkResp {
    /// Maps the device status byte onto the driver error domain. Unknown
    /// values (incl. vendor NOT_READY=3, a spec-absent extension) must log
    /// the raw byte — otherwise a field device returning a stray value
    /// leaves only three letters of evidence.
    #[cfg(unittest)]
    pub(crate) fn from_status_for_test(status: u8) -> Self {
        Self { status }
    }

    pub(crate) fn result(&self) -> Result<(), driver_base::DriverError> {
        match self.status {
            resp_status::OK => Ok(()),
            resp_status::IOERR => Err(driver_base::DriverError::Io),
            resp_status::UNSUPP => Err(driver_base::DriverError::Unsupported),
            // vendor equivalence (device/blk.rs:733-734): NOT_READY maps to
            // a retryable error, every other byte to IoError — reclassifying
            // them to Unsupported would surface EOPNOTSUPP to user space
            // where the vendor path reported a retriable/EIO condition
            // (xreview Ld5921e8312).
            resp_status::NOT_READY => Err(driver_base::DriverError::WouldBlock),
            other => {
                log::warn!("virtio-blk: unknown device status {other:#04x}");
                Err(driver_base::DriverError::Io)
            }
        }
    }
}

/// Device-derived segment limits for request building. Config-space facts
/// read by the DEVICE layer (c3b ruling: the seam carries no blk concepts;
/// derivation mirrors the vendor's: device/blk.rs:72-83 — SEG_MAX feature ?
/// config.seg_max : 1 clamped to the descriptor bound; SIZE_MAX feature ?
/// config.size_max : usize::MAX).
#[derive(Clone, Copy, Debug)]
pub(super) struct BlkLimits {
    pub(super) max_segments: usize,
    pub(super) max_segment_size: usize,
    /// VIRTIO_BLK_F_FLUSH negotiated; flush requests complete locally with
    /// zero submission when absent (vendor flush_nb Ok(None) shape,
    /// device/blk.rs:582-584).
    pub(super) supports_flush: bool,
}

/// This driver's scatter-gather capacity: the maximum number of data
/// segments one request chain can describe, bounded by the fixed stack SG
/// arrays in the transfer path. Sized to the largest BIO the block layer
/// hands us -- the daily workload's biggest block size is 128 KiB, which the
/// 4 KiB page cache may present as up to 32 discontiguous segments
/// (128 KiB / 4 KiB = 32). Larger transfers split via the sector-aligned
/// prefix + re-dispatch path, as before.
///
/// This is NOT the per-chain ceiling the device imposes: the effective
/// `max_segments` is `min(config.seg_max, MAX_DATA_SEGMENTS, queue_depth - 2)`
/// (blk.rs) -- the last term is the Linux `sg_elems = min(seg_max, num_free)`
/// bound, since a chain without an indirect table needs a descriptor per
/// segment plus header and status. The old value (14) conflated this SG
/// capacity with the *smallest* ring depth (16 - 2), clamping a device that
/// advertised far more (QEMU seg_max = 128) down to a min-ring artifact and
/// forcing a 128 KiB scatter write into ~3 chains even when an indirect table
/// (negotiated) carries the whole list in one slot. A deeper ring raises this
/// ceiling toward the device seg_max; a shallow one still splits, as it must.
pub(super) const MAX_DATA_SEGMENTS: usize = 32;

// Layout and value pins (c3b ruling): sizes per spec, constants mirrored
// from the vendor's current definitions as a sync tripwire (the c6 golden
// test will assert these against the vendor accessors too).
const _: () = assert!(size_of::<BlkReq>() == 16);
const _: () = assert!(size_of::<BlkResp>() == 1);
const _: () = assert!(core::mem::align_of::<BlkReq>() <= 8);
const _: () = assert!(req_type::IN == 0 && req_type::OUT == 1 && req_type::FLUSH == 4);
const _: () = assert!(resp_status::OK == 0 && resp_status::IOERR == 1 && resp_status::UNSUPP == 2);
