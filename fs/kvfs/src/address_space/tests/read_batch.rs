// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Buffered reads validate resident batches across truncation and batch boundaries.

use alloc::{sync::Weak, vec, vec::Vec};

use iov_iter::{IovSink, iov_iter_dest, iov_iter_kvec_dest};
use kerrno::{KError, KResult};
use memaddr::PAGE_SIZE_4K;
use pagecache::{Folio, PageCacheKind, PageIndex};
use unittest::def_test;

use super::{AddressSpace, AddressSpaceOperations, VfsResult};

struct PatternOps;
static OPS: PatternOps = PatternOps;

impl AddressSpaceOperations for PatternOps {
    fn read_folio(
        &self,
        _: &AddressSpace,
        folio: &mut Folio,
        index: PageIndex,
    ) -> VfsResult<usize> {
        folio.data().fill(index as u8);
        Ok(PAGE_SIZE_4K)
    }
}

#[def_test]
fn resident_batches_preserve_unaligned_bytes_across_batch_end() {
    let mapping = AddressSpace::new(Weak::new(), &OPS, PageCacheKind::InMemory);
    for index in 0..35 {
        mapping.with_folio_or_create(index, |_| Ok(())).unwrap();
    }
    let size = 34 * PAGE_SIZE_4K + 19;
    let mut output = vec![0xff; size];
    let mut iter = iov_iter_kvec_dest(&mut output);
    let copied = mapping
        .read_from_page_cache(&mut iter, 17, size as u64)
        .unwrap();
    assert_eq!(copied, size - 17);
    for (index, byte) in output[..copied].iter().enumerate() {
        assert_eq!(*byte, ((index + 17) / PAGE_SIZE_4K) as u8);
    }
    assert!(output[copied..].iter().all(|byte| *byte == 0xff));
}

struct RemovingSink<'a> {
    mapping: &'a AddressSpace,
    bytes: Vec<u8>,
}

impl IovSink for RemovingSink<'_> {
    fn count(&self) -> usize {
        3 * PAGE_SIZE_4K - self.bytes.len()
    }

    fn copy_to_iter(&mut self, src: &[u8]) -> KResult<usize> {
        self.bytes.extend_from_slice(src);
        if self.bytes.len() == PAGE_SIZE_4K {
            // Only later pages are removed; the current page is still locked.
            self.mapping
                .i_pages
                .resize_cached_folios(3 * PAGE_SIZE_4K as u64, PAGE_SIZE_4K as u64);
        }
        Ok(src.len())
    }

    fn revert(&mut self, _: usize) -> KResult<()> {
        Err(KError::InvalidInput)
    }
}

#[def_test]
fn buffered_batch_reloads_pages_removed_during_first_copy() {
    let mapping = AddressSpace::new(Weak::new(), &OPS, PageCacheKind::InMemory);
    for index in 0..3 {
        mapping
            .with_folio_or_create(index, |folio| {
                folio.data().fill(0xa5);
                Ok(())
            })
            .unwrap();
    }
    let mut sink = RemovingSink {
        mapping: &mapping,
        bytes: Vec::new(),
    };
    let mut iter = iov_iter_dest(&mut sink);
    assert_eq!(
        mapping.read_from_page_cache(&mut iter, 0, 3 * PAGE_SIZE_4K as u64),
        Ok(3 * PAGE_SIZE_4K)
    );
    assert!(sink.bytes[..PAGE_SIZE_4K].iter().all(|byte| *byte == 0xa5));
    for page in 1..3 {
        assert!(
            sink.bytes[page * PAGE_SIZE_4K..(page + 1) * PAGE_SIZE_4K]
                .iter()
                .all(|byte| *byte == page as u8)
        );
    }
}
