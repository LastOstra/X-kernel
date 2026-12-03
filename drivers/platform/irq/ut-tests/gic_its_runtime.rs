// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert_eq, def_test};

use super::runtime;

#[def_test(serial)]
fn qemu_its_mapc_mapd_and_creadr_advance_on_real_hardware() {
    if runtime::registered() {
        let mut allocator = super::device::DeviceAllocator::new(256, 2);
        let devid = allocator.alloc_devid(2).expect("nonzero test devid");
        let itt_phys = runtime::qemu_itt_phys(devid).expect("ITT slot");
        runtime::qemu_mapc(0, 0).unwrap();
        assert_eq!(runtime::qemu_mapd(devid, 2).unwrap(), itt_phys);
        // B2d [1] flow gate: a binding is required before the LPI can select
        // Fasteoi. This is a software binding; real MAPTI lands in [2].
        assert!(runtime::test_bind_lpi(8192, devid, 0));
        assert!(runtime::lpi_flow(8192).is_some());
        let domain = super::registered_domain().expect("ITS domain").domain_id();
        let desc = kirq::IrqDesc::new(8192, kirq::IrqTrigger::Unknown(0))
            .with_controller(kirq::IrqController::Msi)
            .with_domain(domain);
        assert!(matches!(
            super::select_lpi_flow(desc),
            Some(kirq::IrqFlow::Fasteoi(_))
        ));
        assert_eq!(runtime::property_bytes(), 64 * 1024);
        assert!(!runtime::test_lpi_enabled(8192));
        runtime::test_lpi_unmask(8192);
        assert!(runtime::test_lpi_enabled(8192));
        runtime::test_lpi_mask(8192);
        assert!(!runtime::test_lpi_enabled(8192));
        let creadr = runtime::qemu_creadr().unwrap();
        khal::kprintln!("ITS: test creadr={:#x}", creadr);
        assert_ne!(creadr, 0);
        assert_eq!(creadr & 1, 0, "CREADR.Stalled");

        let entry = runtime::qemu_device_entry(devid).unwrap();
        khal::kprintln!("ITS: test device entry={:#x}", entry);
        // KVM-backed QEMU can expose an ITS frame without a MAPD-backed device
        // table (the SET_DEVICE_ATTR failure path). CREADR still proves command
        // progress; do not assert a table write the environment does not make.
        if entry == 0 {
            khal::kprintln!(
                "ITS: device table unavailable in this QEMU; MAPD table assertion skipped"
            );
        } else {
            // QEMU exposes the Device Table valid bit at bit 0 and the ITT address
            // in four-byte units above bit 2; the observed 0x10900001 therefore
            // decodes to ITT 0x42400000.
            assert_eq!(entry & 1, 1, "MAPD valid bit");
            assert_eq!(
                (entry & !1) << 2,
                itt_phys as u64,
                "device table ITT pointer"
            );
        }
        assert!(runtime::unbind_lpi(8192));
    }
}
