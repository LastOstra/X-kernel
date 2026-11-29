// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! GICv3 control-plane setup smoke test.
//!
//! Creates a VM on a host that advertises the GICv3 guest interface and
//! verifies that `setup_gic` publishes the emulated distributor and
//! redistributor windows. It does not run a guest or claim interrupt-delivery
//! coverage; the ICH register probe lives in `kvmm`.

use kvmm::vm::{Vm, VmConfig};

#[unittest::def_test(serial)]
fn gicv3_setup_publishes_distributor_and_redistributor() -> unittest::TestResult {
    if !matches!(
        kirq::IntrManagerIf::guest_interface(),
        Some(kirq::GuestIrqInterface::GicV3 { .. })
    ) {
        return unittest::TestResult::Ignored;
    }

    let vm = Vm::<super::CurrentArch>::new(VmConfig::new(0, 0, 1)).expect("test VM");
    super::setup_gic(&vm).expect("GICv3 setup");

    let ranges = vm.shared().devices().mmio_ranges();
    assert!(
        ranges.iter().any(|(name, _, _)| name == "vgicd3"),
        "GICD window missing"
    );
    assert!(
        ranges.iter().any(|(name, _, _)| name == "vgicr3"),
        "GICR window missing"
    );
    unittest::TestResult::Ok
}