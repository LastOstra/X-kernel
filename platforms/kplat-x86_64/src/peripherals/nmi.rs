// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Native x86 NMI capability. Sources own their producers and acknowledgments.

#[kiface::provide]
impl kplat::nm_irq::NmiMechanismIf {
    fn early_init() -> bool {
        true
    }

    fn late_init() -> bool {
        true
    }

    fn mode() -> kplat::nm_irq::NmiMode {
        kplat::nm_irq::NmiMode::Hardware
    }

    fn info() -> kplat::nm_irq::NmiSourceInfo {
        kplat::nm_irq::NmiSourceInfo {
            name: "x86 native vector-2 NMI",
        }
    }
}
