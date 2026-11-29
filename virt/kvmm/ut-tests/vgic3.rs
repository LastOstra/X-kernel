// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! GICv3 vGIC software-state tests and host ICH virtualization probe.

use alloc::sync::Arc;

use super::*;
use crate::vdev::VcpuWaker;

struct NoWake;

impl VcpuWaker for NoWake {
    fn wake_vcpu(&self, _: u32) {}
}

#[unittest::def_test(serial)]
fn pending_and_enable_state_are_per_vcpu() {
    let waker: Arc<dyn VcpuWaker> = Arc::new(NoWake);
    let vgic = vgic3::Vgic3::new(2, Arc::downgrade(&waker));

    vgic.set_enabled(0, 33, true);
    vgic.set_pending(0, 33);
    assert!(vgic.is_enabled(0, 33));
    assert_eq!(vgic.pending_word(0, 1), 1 << 1);
    assert_eq!(vgic.enabled_word(0, 1), 1 << 1);
    assert!(!vgic.is_enabled(1, 33));
    assert_eq!(vgic.pending_word(1, 1), 0);

    vgic.clear_pending(0, 33);
    assert_eq!(vgic.pending_word(0, 1), 0);
    vgic.set_enabled(0, 33, false);
    assert!(!vgic.is_enabled(0, 33));
}

#[unittest::def_test(serial)]
fn pending_lr_encodes_group_state_and_priority() {
    let value = vgic3::Vgic3::pending_lr_value(42);
    assert_eq!(value & 0xffff_ffff, 42);
    assert_ne!(value & vgic3::TEST_LR_STATE_MASK, 0);
    assert_ne!(value & vgic3::TEST_LR_GROUP1, 0);
}

#[unittest::def_test(serial)]
fn host_gicv3_virtualization_registers_are_usable() {
    // This is the feasibility gate for the GICv3 virtualization work: it
    // requires a host GICv3 with virtualization extensions (QEMU virt with
    // `-machine virt,virtualization=on,gic-version=3` or real hardware).
    assert!(vgic3::hardware_probe());
}
#[unittest::def_test(serial)]
fn distributor_and_redistributor_expose_gicv3_layout() {
    use crate::mm::mmio::MmioDevice;

    let waker: Arc<dyn VcpuWaker> = Arc::new(NoWake);
    let vgic = vgic3::Vgic3::new(1, Arc::downgrade(&waker));
    let storage = kalloc_types::KBox::new_nowait([0u8; vgicd3::GICD_SIZE as usize])
        .expect("distributor storage");
    let mut gicd = vgicd3::Vgicd3::new(vgic.clone(), 1, storage);

    // GICD_TYPER reports 32 lines of 32 INTIDs and one CPU.
    let typer = gicd.read(0x4, 4);
    assert_eq!(typer & 0x1f, 31);

    // ARE_NS is architecturally required and reads back as set.
    assert_ne!(gicd.read(0x0, 4) & (1 << 4), 0);

    // Enable SPI 33 through GICD_ISENABLER word 1.
    gicd.write_for_vcpu(0x100 + 4, 4, 1 << 1, 0);
    assert!(vgic.is_enabled(0, 33));

    // GICR_TYPER carries the vCPU affinity and the last-frame flag.
    let mut gicr = vgicd3::Vgicr3::new(vgic.clone(), 1);
    let redist_typer = gicr.read(0x8, 8);
    assert_eq!(redist_typer >> 32, 0);
    assert_ne!(redist_typer & (1 << 4), 0);

    // Waking the redistributor reports children awake.
    assert_eq!(gicr.read(0x14, 4), 0);

    // Enable PPI 5 through GICR_ISENABLER0.
    gicr.write(0x1_0100, 4, 1 << 5);
    assert!(vgic.is_enabled(0, 5));
}
