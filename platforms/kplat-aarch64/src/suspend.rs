// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Power control implementation for aarch64.

use kerrno::{KError, KResult};

// The matching assembly frame includes EL1 control registers and all 32 vector registers.
const FRAME_WORDS: usize = 100;

#[kiface::provide]
impl ktask::cpu_park::system_sleep::GuestWakeIf {
    fn prepare(
        _phase: &mut ktask::cpu_park::system_sleep::PreparingWake<'_>,
        _config: (),
    ) -> KResult {
        use crate::peripherals::smccc;
        const PSCI_FEATURES: u32 = 0x8400_000a;
        const SYSTEM_SUSPEND64: u32 = 0xc400_000e;
        // QEMU virt retains the distributor and redistributor MMIO state.
        // Other machines need their own interrupt-controller and device
        // retention contracts before admitting whole-system suspend.
        if rs_fdtree::boot::fdt().and_then(|tree| tree.root_compatible())
            == Some("linux,dummy-virt")
            && !cfg!(feature = "vmm")
            && rs_fdtree::boot::fdt()
                .and_then(|tree| tree.find_compatible("arm,gic-v3"))
                .is_some()
            && smccc::invoke(PSCI_FEATURES, SYSTEM_SUSPEND64 as usize, 0, 0).x0 == 0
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
#[repr(C, align(1024))]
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
    root: usize,
    hvc: usize,
    secondary: usize,
}
// SAFETY: the assembly consumes the repr(C) descriptor synchronously.
// Only this module can construct it. Firmware receives the matching
// frame and resumes on the owning CPU before that borrow expires.
unsafe extern "C" {
    safe fn arm_suspend(request: &mut Request<'_>) -> isize;
    fn arm_resume();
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
    use crate::peripherals::smccc::{self, SmcccConduit};
    let entry = v2p(va!(arm_resume as *const () as usize)).as_usize();
    let root = v2p(va!(kernel_boot::arch::resume_identity_root())).as_usize();
    let mut request = Request {
        frame: &mut frame,
        physical,
        entry,
        root,
        hvc: usize::from(smccc::standard_conduit() == SmcccConduit::Hvc),
        secondary: usize::from(stop),
    };
    let result = arm_suspend(&mut request);
    if result == 0 {
        Ok(())
    } else {
        Err(crate::peripherals::psci::PsciError::from(result as i32).into())
    }
}

#[kiface::provide]
impl FirmwareCpuIf {
    fn stop(phase: &mut StoppingCpu<'_>) -> KResult {
        suspend_cpu(SleepOwner::Secondary(phase))
    }

    fn stopped(cpu: kcpu_id_map::RawCpuId) -> KResult<bool> {
        let raw_cpu = cpu.as_usize();
        use crate::peripherals::smccc;
        const PSCI_AFFINITY_INFO64: u32 = 0xc4000004;
        match smccc::invoke(PSCI_AFFINITY_INFO64, raw_cpu, 0, 0).x0 {
            0 | 2 => Ok(false),
            1 => Ok(true),
            _ => Err(KError::OperationNotSupported),
        }
    }

    fn restart(phase: StoppedCpu) -> KResult {
        let (cpu, frame_address) = phase.context();
        let address = arm_resume as *const () as usize;
        let entry = khal::mem::v2p(khal::mem::va!(address)).as_usize();
        crate::peripherals::psci::cpu_on(cpu, entry, frame_address).map_err(Into::into)
    }
}
