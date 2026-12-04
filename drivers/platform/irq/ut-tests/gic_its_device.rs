// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::def_test;

use super::device::*;

#[def_test]
fn teardown_sequence_is_inv_discard_then_mapd_invalid() {
    let commands = teardown_sequence(7, 3, 0x1234_0000, 0x808_0000);
    let opcodes: [u64; 6] = core::array::from_fn(|index| commands[index].raw()[0] & 0xff);
    assert_eq!(opcodes, [0x0c, 0x05, 0x0f, 0x05, 0x08, 0x05]);
}

#[def_test]
fn full_scan_never_allocates_zero() {
    let mut allocator = DeviceAllocator::new(MAX_DEVICES, 1);
    for expected in 1..MAX_DEVICES {
        assert!(allocator.reserve_devid(expected as u32, 1));
    }
    assert!(!allocator.reserve_devid(1, 1));
    assert_eq!(allocator.state(0), None);
}

#[def_test]
fn event_release_requires_quiescing_devid_release() {
    let mut allocator = DeviceAllocator::new(MAX_DEVICES, 2);
    let devid = 7;
    assert!(allocator.reserve_devid(devid, 2));
    assert!(allocator.mark_bound(devid));
    assert!(allocator.mark_active(devid));
    assert!(allocator.bind_event(devid, 0));
    let event = 0;
    assert!(allocator.has_events(devid));
    assert!(!allocator.release_devid(devid));
    assert!(allocator.mark_quiescing(devid));
    assert!(allocator.release_event(devid, event));
    assert!(!allocator.has_events(devid));
    assert!(allocator.release_devid(devid));
    assert_eq!(allocator.state(devid), None);
}
