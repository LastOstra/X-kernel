// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use kerrno::{KError, KResult};

// The matching assembly frame includes supervisor CSRs and all 32 floating-point registers.
const FRAME_WORDS: usize = 57;

#[kiface::provide]
impl ktask::cpu_park::system_sleep::GuestWakeIf {
    fn prepare(
        _phase: &mut ktask::cpu_park::system_sleep::PreparingWake<'_>,
        _config: (),
    ) -> KResult {
        // This provider restores QEMU virt's PLIC supervisor contexts. Other
        // IRQ controllers require their own save/restore implementation.
        if rs_fdtree::boot::fdt().and_then(|tree| tree.root_compatible()) == Some("riscv-virtio")
            && sbi_rt::probe_extension(sbi_rt::Suspend).is_available()
            && sbi_rt::probe_extension(sbi_rt::Hsm).is_available()
        {
            Ok(())
        } else {
            Err(KError::OperationNotSupported)
        }
    }

    fn finish(_phase: &mut ktask::cpu_park::system_sleep::FinishingWake<'_>) {}
}

#[kiface::provide]
impl ktask::cpu_park::firmware::FirmwareEntryIf {
    fn enter(_phase: &mut ktask::cpu_park::firmware::FirmwareEntry<'_>) -> KResult {
        suspend_cpu(None)
    }
}

unsafe extern "C" {
    fn rv_suspend(frame: usize, frame_phys: usize, entry_phys: usize, secondary: bool) -> isize;
    fn rv_resume();
}

core::arch::global_asm!(include_str!("suspend.S"));

use ktask::cpu_park::firmware::{FirmwareCpuIf, StoppedCpu, StoppingCpu};

// A frame fits within one page even while firmware runs with the MMU off.
#[repr(align(512))]
struct SleepFrame([u64; FRAME_WORDS]);

fn suspend_cpu(secondary: Option<&mut StoppingCpu<'_>>) -> KResult {
    use khal::mem::{v2p, va};

    if karch::local_irq_enabled() {
        return Err(KError::BadState);
    }
    let mut frame = SleepFrame([0; FRAME_WORDS]);
    let address = frame.0.as_mut_ptr() as usize;
    let physical = v2p(va!(address)).as_usize();
    let stop = secondary.is_some();
    if let Some(phase) = secondary {
        phase.publish_frame(physical);
    }
    let entry = v2p(va!(rv_resume as *const () as usize)).as_usize();
    // SAFETY: the aligned frame is on this pinned task's retained stack.
    // The bootstrap runs with translation disabled until it reloads satp.
    // On a secondary hart the owner starts this exact context only after
    // SBI confirms STOPPED, and joins the callback before releasing its stack.
    let result = irq_driver::riscv::with_retained_context(|| unsafe {
        rv_suspend(address, physical, entry, stop)
    });
    match result {
        0 => Ok(()),
        -2 => Err(KError::OperationNotSupported),
        _ => Err(KError::Io),
    }
}

#[kiface::provide]
impl FirmwareCpuIf {
    fn stop(phase: &mut StoppingCpu<'_>) -> KResult {
        suspend_cpu(Some(phase))
    }

    fn stopped(cpu: kcpu_id_map::RawCpuId) -> KResult<bool> {
        let raw_cpu = cpu.as_usize();
        sbi_rt::hart_get_status(raw_cpu)
            .map(|state| state == 1)
            .map_err(|_| KError::Io)
    }

    fn restart(phase: StoppedCpu) -> KResult {
        let (cpu, frame_address) = phase.context();
        let raw_cpu = cpu.as_usize();
        let address = rv_resume as *const () as usize;
        let entry = khal::mem::v2p(khal::mem::va!(address)).as_usize();
        sbi_rt::hart_start(raw_cpu, entry, frame_address)
            .map(|_| ())
            .map_err(|_| KError::Io)
    }
}
