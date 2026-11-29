// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Minimal GICv3 vGIC — injects virtual interrupts via ICH list registers.
//!
//! The guest's GICv3 CPU interface is hardware-virtualized by the GICv3
//! virtualization extensions: `ICH_VMCR_EL2` carries the guest PMR/group
//! enables, `ICH_AP*R*_EL2` the active priorities and `ICH_LR<n>_EL2` the
//! pending virtual interrupts. The distributor and redistributors are
//! software-emulated (see [`super::vgicd3`]); guest accesses to them trap
//! because the emulated windows are outside guest RAM and therefore unmapped
//! in Stage-2.
//!
//! This is a bring-up model: it tracks up to 1024 INTIDs with one pending and
//! one enable bitmap per vCPU, uses a fixed Group-1 priority, and does not yet
//! emulate guest SGI generation (`ICC_SGI1R_EL1`) or maintenance interrupts.
//! It is sufficient to probe whether the host/EL2/ICH path works and to
//! deliver level PPIs/SPIs injected by the VMM.

use alloc::sync::{Arc, Weak};
use core::sync::atomic::{AtomicU64, Ordering};

use kspin::SpinNoPreempt;

use crate::{
    arch::aarch64::Aarch64Vhe,
    vcpu::{MAX_VCPUS, Vcpu},
    vdev::{IrqController, IrqSender, VcpuHook, VcpuHookFactory, VcpuWaker},
};

/// Highest INTID tracked by this bring-up model.
pub(crate) const MAX_IRQS: u32 = 1024;
/// Number of 64-bit words needed for [`MAX_IRQS`].
pub(crate) const WORDS: usize = (MAX_IRQS as usize).div_ceil(64);
/// Number of 32-bit ISENABLER/ISPENDR words needed for [`MAX_IRQS`].
pub(crate) const WORDS32: usize = (MAX_IRQS as usize).div_ceil(32);
/// Architectural maximum number of list registers.
const MAX_LRS: usize = 16;
/// Guest virtual timer PPI.
const GUEST_VTIMER_IRQ: u32 = 27;

// ICH_LR<n>_EL2 fields.
const LR_STATE_SHIFT: u64 = 62;
const LR_STATE_PENDING: u64 = 1 << LR_STATE_SHIFT;
const LR_STATE_ACTIVE: u64 = 2 << LR_STATE_SHIFT;
const LR_STATE_MASK: u64 = 3 << LR_STATE_SHIFT;
const LR_GROUP1: u64 = 1 << 60;
const LR_PRIORITY_SHIFT: u64 = 48;
const LR_DEFAULT_PRIORITY: u64 = 0x80;
const LR_VINTID_MASK: u64 = 0xffff_ffff;

// ICH_VMCR_EL2 fields used by this model.
const VMCR_VENG1: u64 = 1 << 1;
const VMCR_VPMR_SHIFT: u64 = 24;
const VMCR_VPMR_ALL: u64 = 0xff;
const VMCR_DEFAULT: u64 = VMCR_VENG1 | (VMCR_VPMR_ALL << VMCR_VPMR_SHIFT);

// ICH_HCR_EL2.En.
const HCR_EN: u64 = 1;

#[cfg(unittest)]
pub(crate) const TEST_LR_STATE_MASK: u64 = LR_STATE_MASK;
#[cfg(unittest)]
pub(crate) const TEST_LR_GROUP1: u64 = LR_GROUP1;

#[inline(always)]
fn read_ich_vtr() -> u64 {
    let value: u64;
    // SAFETY: ICH_VTR_EL2 is a read-only EL2 register; reading it has no side
    // effects and requires no memory ordering.
    unsafe {
        core::arch::asm!("mrs {}, ICH_VTR_EL2", out(reg) value, options(nomem, nostack));
    }
    value
}

/// Enable the EL2 system-register interface before probing ICH registers.
///
/// # Safety
/// Must run at EL2. The host GICv3 driver normally performs this during CPU
/// interface initialization; the probe repeats it so it also works when the
/// unit test runs before that path.
#[cfg(unittest)]
unsafe fn enable_sre_el2() {
    // SAFETY: caller guarantees EL2; ICC_SRE_EL2.Enable gates the system
    // register interface and is owned by the EL2 GIC setup path.
    // SAFETY: caller guarantees EL2; ICC_SRE_EL2.Enable gates the system
    // register interface and is owned by the EL2 GIC setup path.
    unsafe {
        core::arch::asm!(
            "msr ICC_SRE_EL2, {}",
            in(reg) 0xfu64,
            options(nomem, nostack)
        );
    }
    // SAFETY: ISB orders the ICC_SRE_EL2 write before the first ICH access.
    unsafe {
        core::arch::asm!("isb", options(nomem, nostack));
    }
}

/// Probe the host GICv3 virtualization registers.
///
/// This is a feasibility check, not a functional vGIC: it verifies that the
/// current CPU is at EL2, that `ICH_VTR_EL2` is implemented and that a list
/// register preserves a pending virtual INTID across a write/read cycle.
#[cfg(unittest)]
pub(crate) fn hardware_probe() -> bool {
    use aarch64_cpu::registers::{CurrentEL, Readable};

    if CurrentEL.read(CurrentEL::EL) != 2 {
        log::warn!("[vgic3] probe skipped: not running at EL2");
        return false;
    }
    // SAFETY: checked EL2 above.
    unsafe { enable_sre_el2() };
    let vtr = read_ich_vtr();
    if vtr == 0 {
        log::warn!("[vgic3] probe failed: ICH_VTR_EL2 reads zero");
        return false;
    }
    let _guard = kspin::IrqSave::new();
    write_ich_hcr(0);
    write_ich_vmcr(VMCR_DEFAULT);
    let want_irq = 42u32;
    write_lr(0, Vgic3::pending_lr_value(want_irq));
    let readback = read_lr(0);
    write_lr(0, 0);
    write_ich_vmcr(0);
    write_ich_hcr(0);
    let ok = readback & LR_VINTID_MASK == u64::from(want_irq)
        && readback & LR_STATE_MASK == LR_STATE_PENDING;
    log::info!(
        "[vgic3] probe: VTR={:#x} LRs={} LR0={:#x} ok={}",
        vtr,
        ((vtr & 0xf) as usize) + 1,
        readback,
        ok
    );
    ok
}

#[inline(always)]
fn write_ich_hcr(value: u64) {
    // SAFETY: ICH_HCR_EL2 is an EL2 register owned by this vCPU's world-switch
    // path. The caller holds IRQ exclusion while programming it.
    unsafe {
        core::arch::asm!("msr ICH_HCR_EL2, {}", in(reg) value, options(nomem, nostack));
    }
}

#[inline(always)]
fn read_ich_vmcr() -> u64 {
    let value: u64;
    // SAFETY: ICH_VMCR_EL2 is an EL2 register owned by this vCPU's
    // world-switch path.
    unsafe {
        core::arch::asm!("mrs {}, ICH_VMCR_EL2", out(reg) value, options(nomem, nostack));
    }
    value
}

#[inline(always)]
fn write_ich_vmcr(value: u64) {
    // SAFETY: ICH_VMCR_EL2 is an EL2 register owned by this vCPU's
    // world-switch path.
    unsafe {
        core::arch::asm!("msr ICH_VMCR_EL2, {}", in(reg) value, options(nomem, nostack));
    }
}

macro_rules! read_sysreg {
    ($index:expr, $value:ident, $($n:literal => $reg:ident),+ $(,)?) => {
        match $index {
            $($n => {
                // SAFETY: the register is an EL2-owned GIC virtualization
                // register; the caller bounds `index` to the listed values.
                unsafe {
                    core::arch::asm!(
                        concat!("mrs {}, ", stringify!($reg)),
                        out(reg) $value,
                        options(nomem, nostack)
                    );
                }
            })+
            _ => $value = 0,
        }
    };
}

macro_rules! write_sysreg {
    ($index:expr, $value:expr, $($n:literal => $reg:ident),+ $(,)?) => {
        match $index {
            $($n => {
                // SAFETY: the register is an EL2-owned GIC virtualization
                // register; the caller bounds `index` to the listed values.
                unsafe {
                    core::arch::asm!(
                        concat!("msr ", stringify!($reg), ", {}"),
                        in(reg) $value,
                        options(nomem, nostack)
                    );
                }
            })+
            _ => {}
        }
    };
}

#[inline(always)]
fn read_ap0r(index: usize) -> u64 {
    let value: u64;
    read_sysreg!(index, value,
        0 => ICH_AP0R0_EL2,
        1 => ICH_AP0R1_EL2,
        2 => ICH_AP0R2_EL2,
        3 => ICH_AP0R3_EL2,
    );
    value
}

#[inline(always)]
fn write_ap0r(index: usize, value: u64) {
    write_sysreg!(index, value,
        0 => ICH_AP0R0_EL2,
        1 => ICH_AP0R1_EL2,
        2 => ICH_AP0R2_EL2,
        3 => ICH_AP0R3_EL2,
    );
}

#[inline(always)]
fn read_ap1r(index: usize) -> u64 {
    let value: u64;
    read_sysreg!(index, value,
        0 => ICH_AP1R0_EL2,
        1 => ICH_AP1R1_EL2,
        2 => ICH_AP1R2_EL2,
        3 => ICH_AP1R3_EL2,
    );
    value
}

#[inline(always)]
fn write_ap1r(index: usize, value: u64) {
    write_sysreg!(index, value,
        0 => ICH_AP1R0_EL2,
        1 => ICH_AP1R1_EL2,
        2 => ICH_AP1R2_EL2,
        3 => ICH_AP1R3_EL2,
    );
}

#[inline(always)]
fn read_lr(index: usize) -> u64 {
    let value: u64;
    read_sysreg!(index, value,
        0 => ICH_LR0_EL2,
        1 => ICH_LR1_EL2,
        2 => ICH_LR2_EL2,
        3 => ICH_LR3_EL2,
        4 => ICH_LR4_EL2,
        5 => ICH_LR5_EL2,
        6 => ICH_LR6_EL2,
        7 => ICH_LR7_EL2,
        8 => ICH_LR8_EL2,
        9 => ICH_LR9_EL2,
        10 => ICH_LR10_EL2,
        11 => ICH_LR11_EL2,
        12 => ICH_LR12_EL2,
        13 => ICH_LR13_EL2,
        14 => ICH_LR14_EL2,
        15 => ICH_LR15_EL2,
    );
    value
}

#[inline(always)]
fn write_lr(index: usize, value: u64) {
    write_sysreg!(index, value,
        0 => ICH_LR0_EL2,
        1 => ICH_LR1_EL2,
        2 => ICH_LR2_EL2,
        3 => ICH_LR3_EL2,
        4 => ICH_LR4_EL2,
        5 => ICH_LR5_EL2,
        6 => ICH_LR6_EL2,
        7 => ICH_LR7_EL2,
        8 => ICH_LR8_EL2,
        9 => ICH_LR9_EL2,
        10 => ICH_LR10_EL2,
        11 => ICH_LR11_EL2,
        12 => ICH_LR12_EL2,
        13 => ICH_LR13_EL2,
        14 => ICH_LR14_EL2,
        15 => ICH_LR15_EL2,
    );
}

/// Per-vCPU ICH state saved on exit and reloaded on entry so the guest's
/// virtual CPU-interface view survives VM exits and pCPU migration.
#[derive(Clone, Copy)]
struct Hw {
    vmcr: u64,
    ap0r: [u64; 4],
    ap1r: [u64; 4],
    lr: [u64; MAX_LRS],
}

impl Hw {
    const fn new() -> Self {
        Self {
            vmcr: VMCR_DEFAULT,
            ap0r: [0; 4],
            ap1r: [0; 4],
            lr: [0; MAX_LRS],
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

struct Core {
    /// Pending virtual IRQs (bit N = IRQ N). Set from any CPU; drained on entry.
    pending: [AtomicU64; WORDS],
    /// Guest-visible enable state for this vCPU.
    enabled: [AtomicU64; WORDS],
    /// Task-only cached image, shared by hooks.
    hw: SpinNoPreempt<Hw>,
}

impl Core {
    fn new() -> Self {
        Self {
            pending: [const { AtomicU64::new(0) }; WORDS],
            enabled: [const { AtomicU64::new(0) }; WORDS],
            hw: SpinNoPreempt::new(Hw::new()),
        }
    }
}

/// Per-VM GICv3 virtual interface.
pub struct Vgic3 {
    nr_vcpus: usize,
    nr_lrs: usize,
    /// Number of implemented ICH_AP0R/AP1R register pairs (1, 2 or 4).
    nr_aprs: usize,
    cores: [Core; MAX_VCPUS],
    waker: Weak<dyn VcpuWaker>,
}

impl Vgic3 {
    /// Create a vGIC. The caller must have enabled the host GICv3 virtual CPU
    /// interface (`ICC_SRE_EL2.Enable`) on the current CPU.
    pub fn new(nr_vcpus: usize, waker: Weak<dyn VcpuWaker>) -> Arc<Self> {
        let vtr = read_ich_vtr();
        // ICH_VTR_EL2.LISTREGS is the number of list registers minus one.
        let nr_lrs = (((vtr & 0xf) as usize) + 1).clamp(1, MAX_LRS);
        // ICH_VTR_EL2.PREBITS selects 1, 2 or 4 virtual APR registers; AP
        // registers beyond that count are not implemented and fault.
        let prebits = ((vtr >> 26) & 0x7) as usize;
        let nr_aprs = 1usize << prebits.saturating_sub(5).min(2);
        Arc::new(Self {
            nr_vcpus,
            nr_lrs,
            nr_aprs,
            cores: core::array::from_fn(|_| Core::new()),
            waker,
        })
    }

    /// Return the architectural number of list registers.
    pub fn nr_lrs(&self) -> usize {
        self.nr_lrs
    }

    /// Return whether the host GIC advertises a usable GICv3 virtual CPU
    /// interface. A zero `ICH_VTR_EL2` means the register is not implemented.
    pub fn is_supported(&self) -> bool {
        read_ich_vtr() != 0
    }

    /// Mark `irq` pending for `vcpu`.
    pub fn set_pending(&self, vcpu: u32, irq: u32) {
        if (vcpu as usize) >= self.nr_vcpus || irq >= MAX_IRQS {
            return;
        }
        let word = irq as usize / 64;
        let bit = 1u64 << (irq % 64);
        self.cores[vcpu as usize].pending[word].fetch_or(bit, Ordering::Release);
        if let Some(waker) = self.waker.upgrade() {
            waker.wake_vcpu(vcpu);
        }
    }

    /// Clear a pending `irq` for `vcpu`.
    pub fn clear_pending(&self, vcpu: u32, irq: u32) {
        if (vcpu as usize) >= self.nr_vcpus || irq >= MAX_IRQS {
            return;
        }
        let word = irq as usize / 64;
        let bit = 1u64 << (irq % 64);
        self.cores[vcpu as usize].pending[word].fetch_and(!bit, Ordering::Release);
    }

    /// Enable or disable `irq` for `vcpu`.
    pub fn set_enabled(&self, vcpu: u32, irq: u32, enabled: bool) {
        if (vcpu as usize) >= self.nr_vcpus || irq >= MAX_IRQS {
            return;
        }
        let word = irq as usize / 64;
        let bit = 1u64 << (irq % 64);
        let slot = &self.cores[vcpu as usize].enabled[word];
        if enabled {
            slot.fetch_or(bit, Ordering::Release);
        } else {
            slot.fetch_and(!bit, Ordering::Release);
        }
    }

    /// Return the guest-visible enable state for `irq` on `vcpu`.
    pub fn is_enabled(&self, vcpu: u32, irq: u32) -> bool {
        if (vcpu as usize) >= self.nr_vcpus || irq >= MAX_IRQS {
            return false;
        }
        let word = irq as usize / 64;
        let bit = 1u64 << (irq % 64);
        self.cores[vcpu as usize].enabled[word].load(Ordering::Acquire) & bit != 0
    }

    /// Return a 32-bit GICD/GICR ISENABLER word for `vcpu`.
    pub fn enabled_word(&self, vcpu: u32, word: usize) -> u32 {
        Self::bitmap_word(
            self.cores.get(vcpu as usize).map(|core| &core.enabled),
            word,
        )
    }

    /// Return a 32-bit pending-bit word for `vcpu`.
    pub fn pending_word(&self, vcpu: u32, word: usize) -> u32 {
        Self::bitmap_word(
            self.cores.get(vcpu as usize).map(|core| &core.pending),
            word,
        )
    }

    /// Extract the 32-bit word at `word` from a 64-bit-word bitmap.
    fn bitmap_word(bitmap: Option<&[AtomicU64; WORDS]>, word: usize) -> u32 {
        let Some(bitmap) = bitmap else {
            return 0;
        };
        if word >= WORDS32 {
            return 0;
        }
        let index = word / 2;
        let shift = (word % 2) * 32;
        (bitmap[index].load(Ordering::Acquire) >> shift) as u32
    }

    pub(crate) fn pending_lr_value(irq: u32) -> u64 {
        (irq as u64 & LR_VINTID_MASK)
            | LR_STATE_PENDING
            | LR_GROUP1
            | (LR_DEFAULT_PRIORITY << LR_PRIORITY_SHIFT)
    }

    fn lr_has(&self, hw: &Hw, irq: u32) -> bool {
        hw.lr
            .iter()
            .any(|&lr| lr & LR_VINTID_MASK == irq as u64 && lr & LR_STATE_MASK != 0)
    }

    fn free_lr(&self, hw: &Hw) -> Option<usize> {
        hw.lr[..self.nr_lrs]
            .iter()
            .position(|&lr| lr & LR_STATE_MASK == 0)
    }
}

impl IrqSender for Vgic3 {
    fn inject(&self, vcpu: u32, irq: u32) {
        self.set_pending(vcpu, irq);
    }
}

impl IrqController for Vgic3 {
    fn inject_irq(&self, vcpu_id: u32, irq: u32) {
        self.set_pending(vcpu_id, irq);
    }
}

/// Hook factory for a VM's GICv3 virtual interface.
pub struct Vgic3HookFactory {
    vgic: Arc<Vgic3>,
}

impl Vgic3HookFactory {
    pub fn new(vgic: Arc<Vgic3>) -> Self {
        Self { vgic }
    }
}

impl VcpuHookFactory<Aarch64Vhe> for Vgic3HookFactory {
    fn make_vcpu_hook(&self, _vcpu_id: u32) -> Option<alloc::boxed::Box<dyn VcpuHook<Aarch64Vhe>>> {
        Some(alloc::boxed::Box::new(Vgic3Hook::new(self.vgic.clone())))
    }
}

/// Per-vCPU world-switch hook that syncs pending virtual IRQs with ICH LRs.
pub struct Vgic3Hook {
    vgic: Arc<Vgic3>,
}

impl Vgic3Hook {
    pub fn new(vgic: Arc<Vgic3>) -> Self {
        Self { vgic }
    }
}

impl VcpuHook<Aarch64Vhe> for Vgic3Hook {
    fn on_stop(&mut self, vcpu_id: u32) {
        let Some(core) = self.vgic.cores.get(vcpu_id as usize) else {
            return;
        };
        core.hw.lock().reset();
        for word in &core.pending {
            word.store(0, Ordering::Release);
        }
    }

    fn has_pending_interrupt(&self, vcpu_id: u32) -> bool {
        let Some(core) = self.vgic.cores.get(vcpu_id as usize) else {
            return false;
        };
        let hw = core.hw.lock();
        if hw.lr[..self.vgic.nr_lrs]
            .iter()
            .any(|&lr| lr & LR_STATE_PENDING != 0)
        {
            return true;
        }
        for word in 0..WORDS {
            let pending = core.pending[word].load(Ordering::Acquire);
            let enabled = core.enabled[word].load(Ordering::Acquire);
            if pending & enabled != 0 {
                return true;
            }
        }
        false
    }

    fn on_entry(&mut self, vcpu: &mut Vcpu<Aarch64Vhe>) {
        let vcpu_id = vcpu.vcpu_id;
        if vcpu_id as usize >= self.vgic.nr_vcpus {
            return;
        }
        let vgic = &self.vgic;
        let core = &vgic.cores[vcpu_id as usize];
        let mut saved = core.hw.lock();
        let hw = &mut *saved;

        // The virtual timer is a level PPI: resample it on entry instead of
        // replaying a stale edge. A guest that has not acknowledged an active
        // timer entry keeps it; a deasserted timer drops a pending-only entry.
        let timer_asserted = super::vtimer::is_timer_asserted(vcpu);
        if !timer_asserted {
            for lr in hw.lr[..vgic.nr_lrs].iter_mut() {
                if *lr & LR_VINTID_MASK == GUEST_VTIMER_IRQ as u64 && *lr & LR_STATE_ACTIVE == 0 {
                    *lr = 0;
                }
            }
            vgic.clear_pending(vcpu_id, GUEST_VTIMER_IRQ);
        } else if vgic.is_enabled(vcpu_id, GUEST_VTIMER_IRQ) {
            let word = GUEST_VTIMER_IRQ as usize / 64;
            let bit = 1u64 << (GUEST_VTIMER_IRQ % 64);
            core.pending[word].fetch_or(bit, Ordering::Release);
        }

        // Drain enabled pending bits into free LR slots. Disabled pending
        // lines remain latched and become deliverable when the guest enables
        // them.
        for word in 0..WORDS {
            let mut pending = core.pending[word].load(Ordering::Acquire)
                & core.enabled[word].load(Ordering::Acquire);
            while pending != 0 {
                let bit = pending.trailing_zeros();
                pending &= pending - 1;
                let irq = (word as u32) * 64 + bit;
                if irq >= MAX_IRQS || vgic.lr_has(hw, irq) {
                    continue;
                }
                let Some(slot) = vgic.free_lr(hw) else {
                    break;
                };
                core.pending[word].fetch_and(!(1u64 << bit), Ordering::AcqRel);
                hw.lr[slot] = Vgic3::pending_lr_value(irq);
            }
        }

        // Restore the virtual CPU-interface control and active priorities
        // before the LRs, so guest PMR/group state survives exits and pCPU
        // migration.
        write_ich_vmcr(hw.vmcr);
        for index in 0..vgic.nr_aprs {
            write_ap0r(index, hw.ap0r[index]);
            write_ap1r(index, hw.ap1r[index]);
        }
        for (index, &lr) in hw.lr[..vgic.nr_lrs].iter().enumerate() {
            write_lr(index, lr);
        }
        write_ich_hcr(HCR_EN);
    }

    fn on_exit(&mut self, vcpu_id: u32) {
        if vcpu_id as usize >= self.vgic.nr_vcpus {
            return;
        }
        let core = &self.vgic.cores[vcpu_id as usize];
        let mut saved = core.hw.lock();
        let hw = &mut *saved;

        // Save the virtual CPU-interface state and list registers so they can
        // be reloaded on the next entry (possibly on another pCPU).
        hw.vmcr = read_ich_vmcr();
        for index in 0..self.vgic.nr_aprs {
            hw.ap0r[index] = read_ap0r(index);
            hw.ap1r[index] = read_ap1r(index);
        }
        for index in 0..self.vgic.nr_lrs {
            hw.lr[index] = read_lr(index);
            write_lr(index, 0);
        }
        write_ich_vmcr(0);
        for index in 0..self.vgic.nr_aprs {
            write_ap0r(index, 0);
            write_ap1r(index, 0);
        }
        write_ich_hcr(0);

        super::irq_route::set_guest_active(
            hw.lr[..self.vgic.nr_lrs].iter().any(|lr| {
                lr & LR_VINTID_MASK == GUEST_VTIMER_IRQ as u64 && lr & LR_STATE_ACTIVE != 0
            }),
        );
    }

    fn on_entry_failure(&mut self, vcpu_id: u32) {
        if vcpu_id as usize >= self.vgic.nr_vcpus {
            return;
        }
        // The saved LRs still own the pending work consumed during preparation.
        // No guest ran: preserve that software image, only detach hardware.
        write_ich_hcr(0);
        for index in 0..self.vgic.nr_lrs {
            write_lr(index, 0);
        }
        write_ich_vmcr(0);
        for index in 0..self.vgic.nr_aprs {
            write_ap0r(index, 0);
            write_ap1r(index, 0);
        }
    }
}
