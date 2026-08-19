// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! CPU control operations for LoongArch64.

use super::irq::disable_local_irq;

/// Halt the current CPU.
///
/// Disables local interrupts and remains in the architected idle state until
/// the CPU is reset. This is a terminal operation and never returns.
#[inline]
pub fn stop_cpu() -> ! {
    disable_local_irq();
    loop {
        // SAFETY: local IRQs are disabled and this terminal loop never resumes
        // ordinary execution; `idle` is the architected LoongArch halt state.
        unsafe { loongArch64::asm::idle() }
    }
}

/// Relaxes the current CPU and waits for interrupts.
///
/// It must be called with interrupts enabled, otherwise it will never return.
#[inline]
pub fn await_interrupts() {
    // SAFETY: this executes the architected idle instruction on the current CPU
    // and relies on the caller keeping interrupts enabled so wakeup is possible.
    unsafe { loongArch64::asm::idle() }
}
