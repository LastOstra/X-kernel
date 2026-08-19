// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Power control implementation for kplat-x86_64.

#[cfg(feature = "smp")]
use kcpu_id_map::{LogicalCpuId, raw_cpu_id};
use kerrno::KResult;
use kplat::sys::SysCtrl;
use x86_64::instructions::port::PortWriteOnly;
#[impl_dev_interface]
impl SysCtrl {
    #[cfg(feature = "smp")]
    fn boot_ap(logical_cpu_id: LogicalCpuId, stack_top_paddr: usize) -> KResult {
        use khal::mem::pa;

        let raw_cpu_id = raw_cpu_id(logical_cpu_id).unwrap_or_else(|| {
            panic!(
                "missing raw CPU id mapping for logical CPU {}",
                logical_cpu_id.as_usize()
            )
        });
        crate::mp::start_secondary_cpu(raw_cpu_id, pa!(stack_top_paddr));
        Ok(())
    }

    fn halt() -> ! {
        info!("System halted.");
        karch::stop_cpu()
    }

    fn power_off() -> ! {
        info!("Powering off...");
        // SAFETY: port `0x604` is the QEMU/ACPI power-management shutdown port
        // for this platform, and writing `0x2000` requests power-off.
        unsafe { PortWriteOnly::new(0x604).write(0x2000u16) };
        warn!("QEMU/ACPI power-off returned; halting the current CPU");
        karch::stop_cpu()
    }
}
