// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert_eq, def_test};

use super::hundredths;

#[def_test]
fn loadavg_rounds_scheduler_samples_to_two_decimals() {
    assert_eq!(hundredths(0), 0);
    assert_eq!(hundredths(1 << 15), 50);
    assert_eq!(hundredths(10 << 5), 0);
    assert_eq!(hundredths(11 << 5), 1);
    assert_eq!(hundredths(2047 << 5), 100);
    assert_eq!(hundredths(3 << 16), 300);
}

#[def_test]
fn loadavg_reads_and_rewinds_in_the_reader_pid_namespace() {
    use kvfs::{Filename, Mount, NodePermission, OpenFlags, SuperBlockFlags};
    use unittest::assert;

    let fs = crate::new_procfs(SuperBlockFlags::empty()).unwrap();
    let root = Mount::new_root(&fs).root_path();
    let ns = kidentity::root_pid_namespace();
    let file = Filename::new("/loadavg")
        .open_with_flags_at(
            &root,
            &root,
            OpenFlags::empty().bits(),
            NodePermission::empty(),
            NodePermission::empty(),
            kcred::initial_cred(),
        )
        .unwrap();
    assert_eq!(file.path().getattr().unwrap().mode.permission().bits(), 0o444);
    let mut buf = [0; 128];
    // Allocate after open. A snapshot captured by the opener would miss this PID.
    let first = kidentity::PidHandle::allocate_in(ns).unwrap().root_nr();
    let mut pos = 0;
    assert_eq!(file.read_from(&mut buf[..3], &mut pos).unwrap(), 3);
    let after = ns.last_allocated_nr();
    let count = 3 + file.read_from(&mut buf[3..], &mut pos).unwrap();
    let line = core::str::from_utf8(&buf[..count]).unwrap();
    let mut fields = line.strip_suffix('\n').unwrap().split(' ');
    for _ in 0..3 {
        let (whole, fraction) = fields.next().unwrap().split_once('.').unwrap();
        assert!(whole.parse::<u64>().is_ok());
        assert_eq!(fraction.len(), 2);
        assert!(fraction.parse::<u8>().is_ok());
    }
    let (running, total) = fields.next().unwrap().split_once('/').unwrap();
    assert!(running.parse::<usize>().unwrap() > 0);
    assert!(total.parse::<usize>().unwrap() > 0);
    let pid = fields.next().unwrap().parse::<u32>().unwrap();
    assert!((first..=after).contains(&pid));
    assert!(fields.next().is_none());
    let next = kidentity::PidHandle::allocate_in(ns).unwrap().root_nr();
    let count = file.read_from(&mut buf, &mut 0).unwrap();
    let new_pid = core::str::from_utf8(&buf[..count]).unwrap()
        .split_whitespace().last().unwrap().parse::<u32>().unwrap();
    assert!(new_pid >= next);
}
