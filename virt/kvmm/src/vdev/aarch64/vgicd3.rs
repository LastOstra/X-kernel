// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Minimal GICv3 distributor and redistributor emulation.
//!
//! Guest accesses to the distributors trap because the emulated windows live
//! outside guest RAM and are consequently unmapped in Stage-2. This model
//! implements the register subset a GICv3 guest needs to discover the
//! controller, wake its redistributor, enable SPIs/PPIs and route them to a
//! vCPU. It reproduces Linux's "how many priority bits?" probes through a
//! byte-addressable backing store and keeps enable/pending state in the vGIC
//! software model.
//!
//! Bring-up limits: SPIs are routed to vCPU 0, SGIs are delivered through the
//! redistributor's pending bit only (guest `ICC_SGI1R_EL1` emulation is not
//! implemented yet), and LPIs/ITS are absent.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicU32, Ordering};

use kalloc_types::KBox;

use super::vgic3::{MAX_IRQS, Vgic3, WORDS32};
use crate::mm::mmio::MmioDevice;

/// QEMU virt GICv3 distributor base / size.
pub const GICD_BASE: u64 = 0x0800_0000;
pub const GICD_SIZE: u64 = 0x1_0000;
/// QEMU virt GICv3 redistributor base and architectural frame stride.
pub const GICR_BASE: u64 = 0x080A_0000;
pub const GICR_STRIDE: u64 = 0x2_0000;

const GICD_CTLR: u64 = 0x0000;
const GICD_TYPER: u64 = 0x0004;
const GICD_IIDR: u64 = 0x0008;
const GICD_PIDR2: u64 = 0xFFE8;
const GICD_IGROUPR: u64 = 0x0080;
const GICD_ISENABLER: u64 = 0x0100;
const GICD_ICENABLER: u64 = 0x0180;
const GICD_ISPENDR: u64 = 0x0200;
const GICD_ICPENDR: u64 = 0x0280;
const GICD_IGRPMODR: u64 = 0x0D00;
const GICD_IROUTER: u64 = 0x6000;
const GICD_IROUTER_END: u64 = GICD_IROUTER + 8 * 992;

const GICD_CTLR_ARE_NS: u32 = 1 << 4;
const GICD_CTLR_ENABLE_GRP1: u32 = 1 << 1;
const GICD_CTLR_ENABLE_GRP0: u32 = 1 << 0;

const GICR_CTLR: u64 = 0x0000;
const GICR_IIDR: u64 = 0x0004;
const GICR_TYPER: u64 = 0x0008;
const GICR_WAKER: u64 = 0x0014;
const GICR_SGI_BASE: u64 = 0x1_0000;
const GICR_IGROUPR0: u64 = GICR_SGI_BASE + 0x0080;
const GICR_ISENABLER0: u64 = GICR_SGI_BASE + 0x0100;
const GICR_ICENABLER0: u64 = GICR_SGI_BASE + 0x0180;
const GICR_ISPENDR0: u64 = GICR_SGI_BASE + 0x0200;
const GICR_ICPENDR0: u64 = GICR_SGI_BASE + 0x0280;
const GICR_IPRIORITYR: u64 = GICR_SGI_BASE + 0x0400;
const GICR_IPRIORITY_END: u64 = GICR_IPRIORITYR + 0x1f;
const GICR_ICFGR0: u64 = GICR_SGI_BASE + 0x0C00;
const GICR_ICFGR1: u64 = GICR_ICFGR0 + 4;
const GICR_ICFGR_END: u64 = GICR_ICFGR0 + 8;
const GICR_IGRPMODR0: u64 = GICR_SGI_BASE + 0x0D00;

const GICR_TYPER_LAST: u64 = 1 << 4;
const GUEST_VTIMER_IRQ: u32 = 27;
const SPI_FIRST: u32 = 32;

fn byte_read(regs: &[u8], offset: usize, size: u8) -> u64 {
    let mut value = 0u64;
    for index in 0..size as usize {
        if let Some(byte) = regs.get(offset + index) {
            value |= (*byte as u64) << (8 * index);
        }
    }
    value
}

fn byte_write(regs: &mut [u8], offset: usize, size: u8, value: u64) {
    for index in 0..size as usize {
        if let Some(byte) = regs.get_mut(offset + index) {
            *byte = (value >> (8 * index)) as u8;
        }
    }
}

fn word_offset(offset: u64, base: u64, words: usize) -> Option<usize> {
    if offset >= base && offset < base + (words as u64) * 4 && (offset - base).is_multiple_of(4) {
        Some(((offset - base) / 4) as usize)
    } else {
        None
    }
}

/// Emulated GICv3 distributor for one VM.
pub struct Vgicd3 {
    base: u64,
    regs: KBox<[u8; GICD_SIZE as usize]>,
    vgic: Arc<Vgic3>,
    nr_vcpus: usize,
}

impl Vgicd3 {
    /// Bind caller-owned register storage at the default distributor base.
    pub fn new(
        vgic: Arc<Vgic3>,
        nr_vcpus: usize,
        mut regs: KBox<[u8; GICD_SIZE as usize]>,
    ) -> Self {
        regs.fill(0);
        Self::new_at(GICD_BASE, vgic, nr_vcpus, regs)
    }

    /// Bind caller-owned register storage at an explicit distributor base.
    pub fn new_at(
        base: u64,
        vgic: Arc<Vgic3>,
        nr_vcpus: usize,
        mut regs: KBox<[u8; GICD_SIZE as usize]>,
    ) -> Self {
        regs.fill(0);
        Self {
            base,
            regs,
            vgic,
            nr_vcpus,
        }
    }

    fn set_irq_enabled(&self, vcpu: u32, irq: u32, enabled: bool) {
        self.vgic.set_enabled(vcpu, irq, enabled);
    }
}

impl MmioDevice for Vgicd3 {
    fn name(&self) -> &str {
        "vgicd3"
    }

    fn mmio_range(&self) -> (u64, u64) {
        (self.base, GICD_SIZE)
    }

    fn read(&self, offset: u64, size: u8) -> u64 {
        self.read_for_vcpu(offset, size, 0)
    }

    fn read_for_vcpu(&self, offset: u64, size: u8, vcpu_id: u32) -> u64 {
        match offset {
            GICD_CTLR => {
                let stored = byte_read(&self.regs[..], offset as usize, 4) as u32;
                u64::from(stored | GICD_CTLR_ARE_NS | GICD_CTLR_ENABLE_GRP1 | GICD_CTLR_ENABLE_GRP0)
            }
            GICD_TYPER => u64::from((MAX_IRQS / 32 - 1) | ((self.nr_vcpus as u32 - 1) << 5)),
            GICD_IIDR => 0,
            // GICv3 architecture revision (Linux checks PIDR2[7:4] == 0x3).
            GICD_PIDR2 => 0x30,
            o if word_offset(o, GICD_ISENABLER, WORDS32).is_some() => {
                let word = word_offset(o, GICD_ISENABLER, WORDS32).unwrap_or(0);
                u64::from(self.vgic.enabled_word(vcpu_id, word))
            }
            o if word_offset(o, GICD_ICENABLER, WORDS32).is_some() => {
                let word = word_offset(o, GICD_ICENABLER, WORDS32).unwrap_or(0);
                u64::from(self.vgic.enabled_word(vcpu_id, word))
            }
            o if (GICD_IROUTER..GICD_IROUTER + 8 * 992).contains(&o) => {
                byte_read(&self.regs[..], o as usize, size)
            }
            o => byte_read(&self.regs[..], o as usize, size),
        }
    }

    fn write(&mut self, offset: u64, size: u8, value: u64) {
        self.write_for_vcpu(offset, size, value, 0)
    }

    fn write_for_vcpu(&mut self, offset: u64, size: u8, value: u64, vcpu_id: u32) {
        let value32 = value as u32;
        match offset {
            GICD_CTLR => {
                let stored = value32 | GICD_CTLR_ARE_NS;
                byte_write(&mut self.regs[..], offset as usize, 4, u64::from(stored));
            }
            GICD_TYPER | GICD_IIDR => {}
            o if word_offset(o, GICD_ISENABLER, WORDS32).is_some() => {
                let word = word_offset(o, GICD_ISENABLER, WORDS32).unwrap_or(0);
                for bit in 0..32 {
                    if value32 & (1 << bit) != 0 {
                        let irq = word as u32 * 32 + bit;
                        if irq >= SPI_FIRST {
                            self.set_irq_enabled(vcpu_id, irq, true);
                        }
                    }
                }
            }
            o if word_offset(o, GICD_ICENABLER, WORDS32).is_some() => {
                let word = word_offset(o, GICD_ICENABLER, WORDS32).unwrap_or(0);
                for bit in 0..32 {
                    if value32 & (1 << bit) != 0 {
                        let irq = word as u32 * 32 + bit;
                        if irq >= SPI_FIRST {
                            self.set_irq_enabled(vcpu_id, irq, false);
                        }
                    }
                }
            }
            o if word_offset(o, GICD_ISPENDR, WORDS32).is_some() => {
                let word = word_offset(o, GICD_ISPENDR, WORDS32).unwrap_or(0);
                for bit in 0..32 {
                    if value32 & (1 << bit) != 0 {
                        let irq = word as u32 * 32 + bit;
                        if irq >= SPI_FIRST {
                            self.vgic.set_pending(vcpu_id, irq);
                        }
                    }
                }
            }
            o if word_offset(o, GICD_ICPENDR, WORDS32).is_some() => {
                let word = word_offset(o, GICD_ICPENDR, WORDS32).unwrap_or(0);
                for bit in 0..32 {
                    if value32 & (1 << bit) != 0 {
                        let irq = word as u32 * 32 + bit;
                        if irq >= SPI_FIRST {
                            self.vgic.clear_pending(vcpu_id, irq);
                        }
                    }
                }
            }
            GICD_IGROUPR..=GICD_IGRPMODR => {
                byte_write(&mut self.regs[..], offset as usize, size, value);
            }
            GICD_IROUTER..=GICD_IROUTER_END => {
                // SPIs are routed to vCPU 0 in this bring-up model; only keep
                // the observed affinity for read-back.
                byte_write(&mut self.regs[..], offset as usize, size, value);
            }
            o => byte_write(&mut self.regs[..], o as usize, size, value),
        }
    }
}

/// Emulated GICv3 redistributor frame array for one VM.
pub struct Vgicr3 {
    base: u64,
    stride: u64,
    nr_vcpus: usize,
    vgic: Arc<Vgic3>,
    ctlr: [AtomicU32; crate::vcpu::MAX_VCPUS],
    waker: [AtomicU32; crate::vcpu::MAX_VCPUS],
    igroupr: [AtomicU32; crate::vcpu::MAX_VCPUS],
    igrpmodr: [AtomicU32; crate::vcpu::MAX_VCPUS],
}

impl Vgicr3 {
    /// Create a redistributor array for `nr_vcpus` vCPUs at the default base.
    pub fn new(vgic: Arc<Vgic3>, nr_vcpus: usize) -> Self {
        Self::new_at(GICR_BASE, GICR_STRIDE, vgic, nr_vcpus)
    }

    /// Create a redistributor array for `nr_vcpus` vCPUs at an explicit base.
    pub fn new_at(base: u64, stride: u64, vgic: Arc<Vgic3>, nr_vcpus: usize) -> Self {
        Self {
            base,
            stride,
            nr_vcpus,
            vgic,
            ctlr: core::array::from_fn(|_| AtomicU32::new(0)),
            waker: core::array::from_fn(|_| AtomicU32::new(0)),
            igroupr: core::array::from_fn(|_| AtomicU32::new(0)),
            igrpmodr: core::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    /// Return the redistributor frame index and the offset within it.
    fn decode(&self, offset: u64) -> Option<(usize, u64)> {
        let index = (offset / self.stride) as usize;
        if index >= self.nr_vcpus {
            return None;
        }
        Some((index, offset % self.stride))
    }

    fn typer(&self, index: usize) -> u64 {
        let last = if index + 1 == self.nr_vcpus {
            GICR_TYPER_LAST
        } else {
            0
        };
        // Affinity_Value in [63:32], Processor_Number in [23:8].
        ((index as u64) << 32) | ((index as u64) << 8) | last
    }

    fn set_local_enabled(&self, index: usize, irq: u32, enabled: bool) {
        self.vgic.set_enabled(index as u32, irq, enabled);
        if irq == GUEST_VTIMER_IRQ {
            super::vtimer::set_host_vtimer_irq_enabled(enabled);
        }
    }
}

impl MmioDevice for Vgicr3 {
    fn name(&self) -> &str {
        "vgicr3"
    }

    fn mmio_range(&self) -> (u64, u64) {
        (self.base, self.stride * self.nr_vcpus as u64)
    }

    fn read(&self, offset: u64, size: u8) -> u64 {
        self.read_for_vcpu(offset, size, 0)
    }

    fn read_for_vcpu(&self, offset: u64, _size: u8, _vcpu_id: u32) -> u64 {
        let Some((index, local)) = self.decode(offset) else {
            return 0;
        };
        match local {
            GICR_CTLR => u64::from(self.ctlr[index].load(Ordering::Acquire)),
            GICR_IIDR => 0,
            // The redistributor ID space uses the same offsets as GICD for
            // PIDR2; report the GICv3 architecture revision.
            0xFFE8 | 0x1FFE8 => 0x30,
            GICR_TYPER => self.typer(index),
            GICR_WAKER => u64::from(self.waker[index].load(Ordering::Acquire)),
            GICR_ISENABLER0 | GICR_ICENABLER0 => u64::from(self.vgic.enabled_word(index as u32, 0)),
            GICR_ISPENDR0 | GICR_ICPENDR0 => u64::from(self.vgic.pending_word(index as u32, 0)),
            GICR_IGROUPR0 => u64::from(self.igroupr[index].load(Ordering::Acquire)),
            GICR_IGRPMODR0 => u64::from(self.igrpmodr[index].load(Ordering::Acquire)),
            GICR_IPRIORITYR..=GICR_IPRIORITY_END => 0,
            GICR_ICFGR0..=GICR_ICFGR1 => 0,
            _ => 0,
        }
    }

    fn write(&mut self, offset: u64, size: u8, value: u64) {
        self.write_for_vcpu(offset, size, value, 0)
    }

    fn write_for_vcpu(&mut self, offset: u64, _size: u8, value: u64, _vcpu_id: u32) {
        let Some((index, local)) = self.decode(offset) else {
            return;
        };
        let value32 = value as u32;
        match local {
            GICR_CTLR => self.ctlr[index].store(value32, Ordering::Release),
            GICR_IIDR | GICR_TYPER => {}
            GICR_WAKER => self.waker[index].store(value32, Ordering::Release),
            GICR_IGROUPR0 => self.igroupr[index].store(value32, Ordering::Release),
            GICR_IGRPMODR0 => self.igrpmodr[index].store(value32, Ordering::Release),
            GICR_ISENABLER0 | GICR_ICENABLER0 => {
                let enable = local == GICR_ISENABLER0;
                for bit in 0..32 {
                    if value32 & (1 << bit) != 0 {
                        self.set_local_enabled(index, bit, enable);
                    }
                }
            }
            GICR_ISPENDR0 | GICR_ICPENDR0 => {
                let set = local == GICR_ISPENDR0;
                for bit in 0..32 {
                    if value32 & (1 << bit) != 0 {
                        if set {
                            self.vgic.set_pending(index as u32, bit);
                        } else {
                            self.vgic.clear_pending(index as u32, bit);
                        }
                    }
                }
            }
            GICR_IPRIORITYR..=GICR_ICFGR_END => {
                // Priorities/configuration are not consumed by the bring-up
                // vGIC; acknowledge writes without storing.
            }
            _ => {}
        }
    }
}
