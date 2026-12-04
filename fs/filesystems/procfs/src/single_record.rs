// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! A small read-only procfs record generated in the reading task's context.

use alloc::{string::String, sync::Arc};
use core::fmt;

use kvfs::{
    NodePermission, SeekEndPolicy, SeqFileInode, SeqFileOptions, SeqIterator, SeqTextSink,
    SimpleFs, VfsError, VfsResult,
};

pub(crate) struct SingleRecord(fn() -> VfsResult<String>);

impl SeqIterator for SingleRecord {
    type Item = ();

    fn rewind(&mut self) {}

    fn start(&mut self) -> Option<()> {
        Some(())
    }

    fn next(&mut self) -> Option<()> {
        None
    }

    fn show(&self, item: &(), buf: &mut String) -> fmt::Result {
        self.try_show(item, buf).map_err(|_| fmt::Error)
    }

    fn try_show(&self, (): &(), buf: &mut String) -> VfsResult<()> {
        buf.push_str(&(self.0)()?);
        Ok(())
    }

    fn try_show_into(&self, (): &(), out: &mut dyn SeqTextSink) -> VfsResult<()> {
        let record = (self.0)()?;
        out.try_reserve(record.len())?;
        out.write_str(&record).map_err(|_| VfsError::Io)
    }
}

/// Creates a mode 0444, size-zero proc entry. Each read from offset zero samples
/// again, and sequential short reads consume that same record to EOF.
pub(crate) fn new(
    fs: Arc<SimpleFs>,
    read: fn() -> VfsResult<String>,
) -> Arc<SeqFileInode<SingleRecord>> {
    SeqFileInode::new_regular_with_options(
        fs,
        move || Ok(SingleRecord(read)),
        SeqFileOptions {
            permission: NodePermission::from_bits_truncate(0o444),
            lazy_open: true,
            max_record_bytes: memaddr::PAGE_SIZE_4K,
            reported_size: 0,
            seek_end: SeekEndPolicy::Reject,
            validate_open: None,
            validate_read: None,
            command: None,
        },
    )
}

unittest::path_mod_test!(tests, "../ut-tests/single_record.rs");
