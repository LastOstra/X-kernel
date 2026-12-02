// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use unittest::{assert_eq, def_test};

use super::runtime;

#[def_test]
fn qemu_its_mapc_mapd_and_creadr_advance_on_real_hardware() {
    if runtime::registered()
        && let Some(itt_phys) = runtime::qemu_itt_phys(0)
    {
        runtime::qemu_mapc(0, 0).unwrap();
        assert_eq!(runtime::qemu_mapd(0, 2).unwrap(), itt_phys);
        let creadr = runtime::qemu_creadr().unwrap();
        khal::kprintln!("ITS: test creadr={:#x}", creadr);
        assert_ne!(creadr, 0);
        assert_eq!(creadr & 1, 0, "CREADR.Stalled");

        let entry = runtime::qemu_device_entry(0).unwrap();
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
    }
}
