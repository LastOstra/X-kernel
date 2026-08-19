// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! CPU control operations for AArch64.

use core::arch::asm;

/// Halt the current CPU.
///
/// Masks local exceptions and remains in the architected wait state until the
/// CPU is reset. This is a terminal operation and never returns.
#[inline]
pub fn stop_cpu() -> ! {
    // SAFETY: this is the terminal CPU-stop path. Masking all DAIF exception
    // classes prevents a pseudo-NMI, SError, or debug exception from resuming
    // normal execution after the CPU has published that it stopped.
    unsafe {
        asm!(
            "msr daifset, #0xf",
            options(nomem, nostack, preserves_flags)
        )
    };
    loop {
        aarch64_cpu::asm::wfi();
    }
}

/// Relaxes the current CPU and waits for interrupts.
///
/// It must be called with interrupts enabled, otherwise it will never return.
#[inline]
pub fn await_interrupts() {
    aarch64_cpu::asm::wfi();
}
