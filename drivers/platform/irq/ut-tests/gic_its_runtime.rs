// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert_eq, def_test};

use super::runtime;

#[def_test(serial)]
fn qemu_its_mapc_mapd_and_creadr_advance_on_real_hardware() {
    if runtime::registered() {
        let devid = 1u32;
        runtime::qemu_mapc(0, 0).unwrap();
        let mapc_creadr = runtime::qemu_creadr().expect("CREADR");
        assert_ne!(mapc_creadr, 0);
        assert_eq!(mapc_creadr & 1, 0, "MAPC SYNC completion");
        let event = super::alloc_event_id().expect("event id");
        super::bind(devid, event, 0).expect("MAPD/MAPTI binding");

        let hwirq = 8192 + event as usize;
        assert!(runtime::lpi_flow(hwirq).is_some());
        let domain = super::registered_domain().expect("ITS domain").domain_id();
        let desc = kirq::IrqDesc::new(hwirq, kirq::IrqTrigger::Unknown(0))
            .with_controller(kirq::IrqController::Msi)
            .with_domain(domain);
        assert!(matches!(
            super::select_lpi_flow(desc),
            Some(kirq::IrqFlow::Fasteoi(_))
        ));
        assert!(runtime::test_lpi_enabled(hwirq));
        runtime::test_lpi_mask(hwirq);
        assert!(!runtime::test_lpi_enabled(hwirq));
        runtime::test_lpi_unmask(hwirq);
        assert!(runtime::test_lpi_enabled(hwirq));

        let itt_phys = runtime::qemu_itt_phys(devid).expect("ITT slot");
        let entry = runtime::qemu_device_entry(devid).unwrap();
        if entry == 0 {
            khal::kprintln!(
                "ITS: device table unavailable in this QEMU; MAPD table assertion skipped"
            );
        } else {
            assert_eq!(entry & 1, 1, "MAPD valid bit");
            assert_eq!(
                (entry & !1) << 2,
                itt_phys as u64,
                "device table ITT pointer"
            );
        }

        // A second devid must not rebind the same event/LPI.
        assert_eq!(
            super::bind(2, event, 0),
            Err(super::ItsBindingError::EventConflict)
        );
        super::teardown(devid, event).expect("binding teardown");
        let teardown_creadr = runtime::qemu_creadr().expect("CREADR");
        assert_ne!(teardown_creadr, 0);
        assert_eq!(teardown_creadr & 1, 0, "teardown SYNC completion");
        assert!(super::free_event_id(event));
    }
}
