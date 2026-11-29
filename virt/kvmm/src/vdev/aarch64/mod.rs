// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! AArch64-specific virtual devices and host IRQ glue.

pub mod irq_route;
pub mod vgic;
pub mod vgic3;
unittest::path_mod_test!(vgic3_tests, "../../../ut-tests/vgic3.rs");
pub mod vgicd;
pub mod vgicd3;
pub mod vpsci;
pub mod vtimer;
