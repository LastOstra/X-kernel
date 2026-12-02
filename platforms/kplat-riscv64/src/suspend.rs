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
    fn enter(phase: &mut ktask::cpu_park::firmware::FirmwareEntry<'_>) -> KResult {
        suspend_cpu(SleepOwner::System(phase))
    }
}

core::arch::global_asm!(include_str!("suspend.S"));

use ktask::cpu_park::firmware::{FirmwareCpuIf, StoppedCpu, StoppingCpu};

// A frame fits within one page even while firmware runs with the MMU off.
#[repr(C, align(512))]
struct SleepFrame([u64; FRAME_WORDS]);

enum SleepOwner<'a, 'transaction> {
    System(&'a mut ktask::cpu_park::firmware::FirmwareEntry<'transaction>),
    Secondary(&'a mut StoppingCpu<'transaction>),
}

// The ABI descriptor is private to the platform transition. Its exclusive borrow
// keeps the aligned frame live through firmware return. The physical
// alias, resume routine and stop mode are derived here under the owner.
#[repr(C)]
struct Request<'a> {
    frame: &'a mut SleepFrame,
    physical: usize,
    entry: usize,
    secondary: usize,
}
// SAFETY: the assembly consumes the repr(C) descriptor synchronously.
// Only this module can construct it. Firmware receives the matching
// frame and resumes on the owning CPU before that borrow expires.
unsafe extern "C" {
    safe fn rv_suspend(request: &mut Request<'_>) -> isize;
    fn rv_resume();
}

fn suspend_cpu(owner: SleepOwner<'_, '_>) -> KResult {
    use khal::mem::{v2p, va};

    if karch::local_irq_enabled() {
        return Err(KError::BadState);
    }
    let mut frame = SleepFrame([0; FRAME_WORDS]);
    let address = frame.0.as_mut_ptr() as usize;
    let physical = v2p(va!(address)).as_usize();
    let stop = match owner {
        SleepOwner::System(_transaction) => false,
        SleepOwner::Secondary(phase) => {
            phase.publish_frame(physical);
            true
        }
    };
    let entry = v2p(va!(rv_resume as *const () as usize)).as_usize();
    let mut request = Request {
        frame: &mut frame,
        physical,
        entry,
        secondary: usize::from(stop),
    };
    let result = irq_driver::riscv::with_retained_context(|| rv_suspend(&mut request));
    match result {
        0 => Ok(()),
        -2 => Err(KError::OperationNotSupported),
        _ => Err(KError::Io),
    }
}

#[kiface::provide]
impl FirmwareCpuIf {
    fn stop(phase: &mut StoppingCpu<'_>) -> KResult {
        suspend_cpu(SleepOwner::Secondary(phase))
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
