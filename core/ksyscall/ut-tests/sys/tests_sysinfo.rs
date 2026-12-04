// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::{sync::Arc, vec};
use core::mem::{offset_of, size_of};

use kns::{NsFd, TimeNamespace, time::TimeNamespaceOffsets};
use ktime_types::{TimeSpan, TimeSpec};
use linux_raw_sys::general::{CLOCK_BOOTTIME, timespec};
use posix_types::{UserPtr, system::k_sysinfo};
use unittest::def_test;
use unittest_support::{TestUserBuffer, TestUserValue};

use super::{sys_sysinfo, sysinfo_uptime_seconds};

#[def_test]
fn test_sysinfo_uptime_rounding_and_saturation() {
    assert_eq!(
        sysinfo_uptime_seconds(TimeSpan::from_secs(0), TimeSpec::ZERO),
        0
    );
    assert_eq!(
        sysinfo_uptime_seconds(TimeSpan::from_nanos(1), TimeSpec::ZERO),
        1
    );
    assert_eq!(
        sysinfo_uptime_seconds(TimeSpan::from_secs(2), TimeSpec::ZERO),
        2
    );
    assert_eq!(
        sysinfo_uptime_seconds(TimeSpan::from_nanos(2_000_000_001), TimeSpec::ZERO),
        3
    );
    assert_eq!(
        sysinfo_uptime_seconds(TimeSpan::from_secs(u64::MAX), TimeSpec::ZERO),
        isize::MAX
    );
}

#[def_test]
fn test_sysinfo_rounds_after_time_namespace_offset() {
    let elapsed = TimeSpan::from_nanos(2_250_000_000);
    let forward = TimeSpec::from_parts(120, 750_000_000).unwrap();
    let backward = TimeSpec::from_parts(-2, 500_000_000).unwrap();
    assert_eq!(sysinfo_uptime_seconds(elapsed, forward), 123);
    assert_eq!(sysinfo_uptime_seconds(elapsed, backward), 1);
}

#[def_test(user)]
fn test_sysinfo_uptime_matches_boot_clock() {
    assert_uptime_matches_boot_clock();
}

#[def_test(user)]
fn test_sysinfo_uptime_in_time_namespace() {
    let process = kprocess::current_user_process();
    let original = process.nsproxy().unwrap();
    let time_ns = TimeNamespace::with_offsets(TimeNamespaceOffsets {
        monotonic: TimeSpec::ZERO,
        boottime: TimeSpec::from_parts(120, 750_000_000).unwrap(),
    });
    let shifted = original
        .with_namespace(&NsFd::Time(Arc::new(time_ns)))
        .unwrap();
    process.apply_setns(shifted, None, None).unwrap();
    assert_uptime_matches_boot_clock();
    process.apply_setns(original, None, None).unwrap();
}

fn assert_uptime_matches_boot_clock() {
    let size = size_of::<k_sysinfo>();
    let buf = TestUserBuffer::new(size).unwrap();
    let clock = TestUserValue::from_value(timespec {
        tv_sec: 0,
        tv_nsec: 0,
    })
    .unwrap();
    crate::time::sys_clock_gettime(CLOCK_BOOTTIME as i32, UserPtr::from(clock.as_user_ptr()))
        .unwrap();
    let before = clock.read();
    let ptr = UserPtr::from(buf.as_user_ptr::<k_sysinfo>());
    sys_sysinfo(ptr).unwrap();
    let bytes = buf.read_bytes(size).unwrap();
    let uptime = i64::from_ne_bytes(bytes[..8].try_into().unwrap());
    crate::time::sys_clock_gettime(CLOCK_BOOTTIME as i32, UserPtr::from(clock.as_user_ptr()))
        .unwrap();
    let after = clock.read();
    // Compare independent ABI reads, not the conversion helper under test.
    let before_rounded = before.tv_sec + i64::from(before.tv_nsec != 0);
    let after_rounded = after.tv_sec + i64::from(after.tv_nsec != 0);
    assert!(uptime >= before_rounded && uptime <= after_rounded);
}

#[def_test(user)]
fn test_sysinfo_zeroes_abi_padding() {
    let size = size_of::<k_sysinfo>();
    let buf = TestUserBuffer::new(size).unwrap();
    buf.write_bytes(&vec![0x5a; size]).unwrap();

    sys_sysinfo(UserPtr::from(buf.as_user_ptr::<k_sysinfo>())).unwrap();

    let bytes = buf.read_bytes(size).unwrap();
    let gap = offset_of!(k_sysinfo, pad) + size_of::<u16>()..offset_of!(k_sysinfo, totalhigh);
    let tail = offset_of!(k_sysinfo, mem_unit) + size_of::<u32>()..size;
    assert!(bytes[gap].iter().all(|&byte| byte == 0));
    assert!(bytes[tail].iter().all(|&byte| byte == 0));
}


#[def_test(user)]
fn test_sysinfo_reports_live_threads() {
    let size = size_of::<k_sysinfo>();
    let buf = TestUserBuffer::new(size).unwrap();
    let mut matched = false;
    // Task creation/retirement can race these independent samples. Retry instead
    // of requiring two different interfaces to observe an atomic system snapshot.
    for _ in 0..32 {
        let before = ktask::freezer::active_task_count() as u16;
        sys_sysinfo(UserPtr::from(buf.as_user_ptr::<k_sysinfo>())).unwrap();
        let after = ktask::freezer::active_task_count() as u16;
        let bytes = buf.read_bytes(size).unwrap();
        let pos = offset_of!(k_sysinfo, procs);
        let observed = u16::from_ne_bytes([bytes[pos], bytes[pos + 1]]);
        if before == observed || after == observed {
            matched = true;
            break;
        }
    }
    assert!(matched);
}
