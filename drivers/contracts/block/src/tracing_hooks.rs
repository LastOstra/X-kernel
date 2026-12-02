// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Optional block trace hooks (filled by `ktracing` when tracepoints are used).
//!
//! The call sites mirror the Linux `block_bio_queue`, `block_rq_issue` and
//! `block_rq_complete` tracepoints. Before registration every fire is a no-op,
//! and the registered callbacks are the `ktracepoint` functions themselves, so
//! the static-key check keeps disabled events free.

use kspin::{SpinNoIrq, static_lock};

use crate::BioOperation;

/// One traced bio/request: packed device number, whole-disk sector, sector
/// count, and the ASCII Linux rwbs code. `rq_complete` additionally carries a
/// zero for success or a shifted [`DriverError`] discriminant for failure.
type BlockTraceFn = fn(devt: u64, sector: u64, nr_sector: u64, rwbs: u64);
type BlockCompleteFn = fn(devt: u64, sector: u64, nr_sector: u64, rwbs: u64, errors: u64);

struct Hooks {
    bio_queue: Option<BlockTraceFn>,
    rq_issue: Option<BlockTraceFn>,
    rq_complete: Option<BlockCompleteFn>,
}

static_lock! {
    static HOOKS: SpinNoIrq<Hooks> = SpinNoIrq::new(Hooks {
        bio_queue: None,
        rq_issue: None,
        rq_complete: None,
    });
}

/// Called once from `ktracing` init. Before that, fires are no-ops.
///
/// Callbacks run with the traced object still intact: `bio_queue` and
/// `rq_issue` in submitting task context, `rq_complete` in completion context
/// (IRQ or softirq, possibly under a device lock). Callbacks must not
/// allocate, block, or reenter the block layer.
pub fn register_block_trace_hooks(
    bio_queue: BlockTraceFn,
    rq_issue: BlockTraceFn,
    rq_complete: BlockCompleteFn,
) {
    let mut g = HOOKS.lock();
    g.bio_queue = Some(bio_queue);
    g.rq_issue = Some(rq_issue);
    g.rq_complete = Some(rq_complete);
}

/// ASCII code for the Linux `rwbs` letter of an operation.
pub(crate) const fn bio_rwbs(operation: BioOperation) -> u64 {
    match operation {
        BioOperation::Read => b'R' as u64,
        BioOperation::Write => b'W' as u64,
        BioOperation::Flush => b'F' as u64,
    }
}

pub(crate) fn fire_block_bio_queue(devt: u64, sector: u64, nr_sector: u64, rwbs: u64) {
    if let Some(f) = HOOKS.lock().bio_queue {
        f(devt, sector, nr_sector, rwbs);
    }
}

pub(crate) fn fire_block_rq_issue(devt: u64, sector: u64, nr_sector: u64, rwbs: u64) {
    if let Some(f) = HOOKS.lock().rq_issue {
        f(devt, sector, nr_sector, rwbs);
    }
}

pub(crate) fn fire_block_rq_complete(
    devt: u64,
    sector: u64,
    nr_sector: u64,
    rwbs: u64,
    errors: u64,
) {
    if let Some(f) = HOOKS.lock().rq_complete {
        f(devt, sector, nr_sector, rwbs, errors);
    }
}
