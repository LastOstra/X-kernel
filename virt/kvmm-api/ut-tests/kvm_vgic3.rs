// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! KVM vGICv3 device ABI checks.

use core::mem::size_of;

use super::*;

#[unittest::def_test(serial)]
fn create_device_and_attr_structs_match_linux_abi() {
    assert_eq!(size_of::<KvmCreateDevice>(), 12);
    assert_eq!(size_of::<KvmDeviceAttr>(), 24);
}

#[unittest::def_test(serial)]
fn device_control_capability_and_vcpu_limit_are_advertised() {
    assert_eq!(KvmDevice::check_extension(KVM_CAP_DEVICE_CTRL), 1);
    assert_eq!(
        KvmDevice::check_extension(KVM_CAP_NR_VCPUS),
        KVM_MAX_VCPUS
    );
    assert_eq!(
        KvmDevice::check_extension(KVM_CAP_MAX_VCPUS),
        KVM_MAX_VCPUS
    );
}
