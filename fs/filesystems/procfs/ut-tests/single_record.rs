// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::{format, sync::Arc};
use core::sync::atomic::{AtomicUsize, Ordering};

use kvfs::{DirMapping, FileSystemType, Filename, Mount, NodePermission, OpenFlags, SimpleDir, SimpleFs, VfsError};
use unittest::{assert_eq, def_test};

#[def_test]
fn single_record_retries_read_errors_pins_short_reads_and_refreshes_on_rewind() {
    static FS_TYPE: FileSystemType = FileSystemType::internal("procfs-record-test");
    static SAMPLES: AtomicUsize = AtomicUsize::new(0);

    SAMPLES.store(0, Ordering::Relaxed);
    let fs = SimpleFs::new_with(&FS_TYPE, 0, |fs| {
        let mut root = DirMapping::new();
        root.add("sample", super::new(fs.clone(), || {
            let generation = SAMPLES.fetch_add(1, Ordering::Relaxed);
            if generation == 0 {
                Err(VfsError::OutOfRange)
            } else {
                Ok(format!("sample-{generation}\n"))
            }
        }));
        SimpleDir::new_maker(fs, Arc::new(root))
    }).unwrap();
    let root = Mount::new_root(&fs).root_path();
    let file = Filename::new("/sample").open_with_flags_at(
        &root, &root, OpenFlags::empty().bits(), NodePermission::empty(),
        NodePermission::empty(), kcred::initial_cred(),
    ).unwrap();
    let attrs = file.path().getattr().unwrap();
    assert_eq!(attrs.mode.permission().bits(), 0o444);
    assert_eq!(attrs.size, 0);
    assert_eq!(SAMPLES.load(Ordering::Relaxed), 0);
    let mut buf = [0; 32];
    let mut pos = 0;
    assert_eq!(file.read_from(&mut buf, &mut pos), Err(VfsError::OutOfRange));
    assert_eq!(pos, 0);
    assert_eq!(file.read_from(&mut buf[..3], &mut pos).unwrap(), 3);
    let count = 3 + file.read_from(&mut buf[3..], &mut pos).unwrap();
    assert_eq!(&buf[..count], b"sample-1\n");
    assert_eq!(file.read_from(&mut buf, &mut pos).unwrap(), 0);
    let count = file.read_from(&mut buf, &mut 0).unwrap();
    assert_eq!(&buf[..count], b"sample-2\n");
}
