// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use rs_fdtree::LinuxFdt;

use crate::cpu_id::{RawCpuId, cpu_map_initialized, load_cpu_id_map_from_fdt};

#[inline]
pub(crate) const fn normalize_raw_id(raw_cpu_id: RawCpuId) -> RawCpuId {
    raw_cpu_id
}

fn load_raw_cpu_ids_from_fdt(fdt: &LinuxFdt<'_>) {
    let is_truncated = load_cpu_id_map_from_fdt(fdt, normalize_raw_id);
    if is_truncated {
        log::warn!(
            "device tree describes more CPUs than NR_CPUS={}; extra CPUs ignored",
            kbuild_config::NR_CPUS
        );
    }
}

pub(crate) fn ensure_runtime_cpu_id_map() {
    if cpu_map_initialized() {
        return;
    }

    let Some(fdt) = crate::cpu_id::runtime_fdt() else {
        return;
    };
    load_raw_cpu_ids_from_fdt(fdt);
}

pub fn init_boot_cpu_id_map(dtb_paddr: usize) {
    // Early bootstrap runs before rs_fdtree::boot publishes its global handle.
    // Keep the raw-pointer path here; runtime_fdt() is only for later callers.
    #[cfg(unittest)]
    let _early_boot = crate::cpu_id::EarlyBootGuard::enter();

    if cpu_map_initialized() || dtb_paddr == 0 {
        return;
    }
    bootstrap_from_ptr(dtb_paddr);
}

#[cfg(unittest)]
pub(crate) fn bootstrap_from_ptr_for_test(dtb_vaddr: *const u8) {
    let _early_boot = crate::cpu_id::EarlyBootGuard::enter();
    crate::arch::imp::bootstrap_from_ptr_vaddr(dtb_vaddr);
}

#[cfg(unittest)]
pub(crate) fn bootstrap_from_ptr_vaddr(dtb_vaddr: *const u8) {
    // SAFETY: the unittest passes a leaked, fully initialized DTB blob.
    let Ok(fdt) = (unsafe { LinuxFdt::from_ptr(dtb_vaddr) }) else {
        return;
    };
    if !cpu_map_initialized() {
        load_raw_cpu_ids_from_fdt(&fdt);
    }
}

fn bootstrap_from_ptr(dtb_paddr: usize) {
    let dtb_vaddr = kaddr_layout::p2v(dtb_paddr) as *const u8;
    #[expect(
        clippy::expect_used,
        reason = "CG-021-no-panic-on-reachable-failure: Fatal boot: the firmware CPU-map device \
                  tree is invalid; early CPU initialization has no error return or recovery"
    )]
    // SAFETY: `dtb_paddr` comes from boot firmware; after `p2v` it points to
    // the readable DTB blob used for CPU enumeration during early boot.
    let fdt = unsafe { LinuxFdt::from_ptr(dtb_vaddr) }
        .expect("RISC-V boot CPU mapping requires a valid device tree");
    load_raw_cpu_ids_from_fdt(&fdt);
}
