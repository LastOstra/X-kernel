// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Device-tree PCI host facts and legacy INTx routing.
//!
//! The types and policy previously lived in `of`; they now live with the
//! firmware device seam. `host_id` preserves the host node identity so MSI mapping does not
//! have to search for the host a second time.

use fwnode::FwNodeId;
use rs_fdtree::{FdtNode, LinuxFdt};

/// Interrupt trigger mode decoded from firmware cells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptTrigger {
    /// Interrupt asserted on the rising edge.
    EdgeRising,
    /// Interrupt asserted on the falling edge.
    EdgeFalling,
    /// Interrupt active while the line is high.
    LevelHigh,
    /// Interrupt active while the line is low.
    LevelLow,
    /// Undecoded trigger flags; carries the raw flag bits.
    Unknown(u32),
}

/// Interrupt controller family owning a decoded interrupt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptControllerKind {
    /// ARM GIC (v2/v3/v4) family.
    Gic,
    /// RISC-V PLIC.
    Plic,
    /// Controller whose compatible string this layer does not know.
    Unknown,
}

/// Configuration access mechanism of a generic PCI host bridge.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PciHostCam {
    /// Legacy memory-mapped config access (256 bytes per device function).
    Cam,
    /// PCI Express enhanced configuration access mechanism (4 KiB per device).
    Ecam,
}

/// Facts about a generic PCI host bridge: config window, mechanism, and bus
/// range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciHostInfo {
    /// Config access mechanism (`Cam` or `Ecam`).
    pub cam: PciHostCam,
    /// Physical base of the config space window.
    pub ecam_base: u64,
    /// Size of the config space window in bytes.
    pub ecam_size: u64,
    /// First bus number in the bridge's `bus-range`.
    pub bus_start: u8,
    /// Last bus number in the bridge's `bus-range`.
    pub bus_end: u8,
    /// Host bridge firmware-node identity; `None` for ACPI MCFG.
    pub host_id: Option<FwNodeId>,
}

/// One CPU-visible memory window from a PCI host bridge's `ranges`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciRangeInfo {
    /// CPU physical base address of the window.
    pub cpu_base: u64,
    /// Window size in bytes.
    pub size: u64,
    /// Whether the range is marked prefetchable.
    pub prefetchable: bool,
}

/// A fully decoded interrupt: number, trigger mode, and owning controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InterruptInfo {
    /// Global IRQ number (GIC SPI/PPI numbering applied).
    pub irq: usize,
    /// Decoded trigger mode.
    pub trigger: InterruptTrigger,
    /// Controller family the interrupt belongs to.
    pub controller: InterruptControllerKind,
}

/// Returns the first generic PCI host bridge in `fdt`.
pub(super) fn host_info(fdt: &LinuxFdt<'_>) -> Option<PciHostInfo> {
    let node = generic_pci_host_in(fdt)?;
    let cam = if node.is_compatible("pci-host-cam-generic") {
        PciHostCam::Cam
    } else {
        PciHostCam::Ecam
    };
    let reg = node.reg()?.next()?;
    let [bus_start, bus_end] = property_u32_cells::<2>(node, "bus-range").unwrap_or([0, 0xff]);
    Some(PciHostInfo {
        cam,
        ecam_base: reg.starting_address as usize as u64,
        ecam_size: reg.size as u64,
        bus_start: bus_start as u8,
        bus_end: bus_end as u8,
        host_id: Some(FwNodeId::new(node.offset())),
    })
}

/// Returns the host bridge's preferred memory window from `ranges`.
pub(super) fn non_prefetchable_mem_range(fdt: &LinuxFdt<'_>) -> Option<PciRangeInfo> {
    const PCI_ADDR_SPACE_MASK: u32 = 0x0300_0000;
    const PCI_ADDR_SPACE_MEM32: u32 = 0x0200_0000;
    const PCI_ADDR_SPACE_MEM64: u32 = 0x0300_0000;
    const PCI_ADDR_PREFETCH: u32 = 0x4000_0000;

    let node = generic_pci_host_in(fdt)?;
    let child = node.cell_sizes();
    let parent_address_cells = node.parent_property_u32("#address-cells").unwrap_or(2) as usize;
    let total_cells = child.address_cells + parent_address_cells + child.size_cells;
    let value = node.property("ranges")?.value;
    if total_cells == 0 || value.len() < total_cells * 4 {
        return None;
    }

    let mut preferred = None;
    let mut fallback = None;
    for chunk in value.chunks_exact(total_cells * 4) {
        let mut cells = [0u32; 7];
        if total_cells > cells.len() {
            return None;
        }
        for (idx, word) in chunk.chunks_exact(4).enumerate() {
            cells[idx] = u32::from_be_bytes(word.try_into().ok()?);
        }
        let flags = cells[0];
        let space = flags & PCI_ADDR_SPACE_MASK;
        if space != PCI_ADDR_SPACE_MEM32 && space != PCI_ADDR_SPACE_MEM64 {
            continue;
        }
        let parent_start = child.address_cells;
        let parent_end = parent_start + parent_address_cells;
        let size_end = parent_end + child.size_cells;
        let cpu_base = parse_cells_u64(&cells[parent_start..parent_end])?;
        let size = parse_cells_u64(&cells[parent_end..size_end])?;
        let range = PciRangeInfo {
            cpu_base,
            size,
            prefetchable: (flags & PCI_ADDR_PREFETCH) != 0,
        };
        if !range.prefetchable {
            preferred = Some(range);
            break;
        }
        fallback = Some(range);
    }

    preferred.or(fallback)
}

/// Resolves a legacy INTx route through the bridge's `interrupt-map`.
pub(super) fn legacy_interrupt(
    fdt: &LinuxFdt<'_>,
    bus: u8,
    device: u8,
    function: u8,
    pin: u8,
) -> Option<InterruptInfo> {
    let node = generic_pci_host_in(fdt)?;
    let child_address_cells = node.cell_sizes().address_cells;
    let child_interrupt_cells = property_u32(node, "#interrupt-cells").unwrap_or(1) as usize;
    if child_address_cells != 3 || child_interrupt_cells != 1 {
        return None;
    }
    let key_cells = child_address_cells + child_interrupt_cells;

    let mut key = [0u32; 4];
    key[0] = ((bus as u32) << 16) | ((device as u32) << 11) | ((function as u32) << 8);
    key[1] = 0;
    key[2] = 0;
    key[3] = pin as u32;

    let mask_bytes = node.property("interrupt-map-mask")?.value;
    if mask_bytes.len() < key_cells * 4 {
        return None;
    }
    let mut mask = [0u32; 4];
    for (idx, word) in mask_bytes.chunks_exact(4).take(key_cells).enumerate() {
        mask[idx] = u32::from_be_bytes(word.try_into().ok()?);
    }

    let map = node.property("interrupt-map")?.value;
    let mut offset = 0usize;
    while offset + (key_cells + 1) * 4 <= map.len() {
        let mut child = [0u32; 4];
        for (idx, slot) in child.iter_mut().enumerate().take(key_cells) {
            let start = offset + idx * 4;
            *slot = u32::from_be_bytes(map[start..start + 4].try_into().ok()?);
        }
        offset += key_cells * 4;

        let phandle = u32::from_be_bytes(map[offset..offset + 4].try_into().ok()?);
        offset += 4;
        let controller_node = find_node_by_phandle_in(fdt, phandle)?;
        let parent_address_cells =
            property_u32(controller_node, "#address-cells").unwrap_or(0) as usize;
        let parent_interrupt_cells =
            property_u32(controller_node, "#interrupt-cells").unwrap_or(0) as usize;
        let parent_total_cells = parent_address_cells + parent_interrupt_cells;
        let mut parent = [0u32; MAX_PHANDLE_ARGS];
        if parent_total_cells > parent.len() {
            return None;
        }
        if offset + parent_total_cells * 4 > map.len() {
            return None;
        }
        for (idx, slot) in parent.iter_mut().enumerate().take(parent_total_cells) {
            let start = offset + idx * 4;
            *slot = u32::from_be_bytes(map[start..start + 4].try_into().ok()?);
        }
        offset += parent_total_cells * 4;

        let matched = child
            .iter()
            .zip(mask.iter())
            .zip(key.iter())
            .take(key_cells)
            .all(|((&child, &mask), &key)| (child & mask) == (key & mask));
        if !matched {
            continue;
        }

        let controller = controller_kind(controller_node);
        return parse_interrupt_by_controller(
            controller,
            &parent[parent_address_cells..parent_total_cells],
        );
    }

    None
}

const MAX_PHANDLE_ARGS: usize = 16;

fn property_u32_cells<const N: usize>(node: FdtNode<'_, '_>, name: &str) -> Option<[u32; N]> {
    let value = node.property(name)?.value;
    if value.len() < N * 4 {
        return None;
    }

    let mut cells = [0u32; N];
    for (idx, chunk) in value.chunks_exact(4).take(N).enumerate() {
        cells[idx] = u32::from_be_bytes(chunk.try_into().ok()?);
    }
    Some(cells)
}

fn property_u32(node: FdtNode<'_, '_>, name: &str) -> Option<u32> {
    node.property_u32(name)
}

fn parse_cells_u64(cells: &[u32]) -> Option<u64> {
    match cells {
        [value] => Some(*value as u64),
        [hi, lo] => Some(((*hi as u64) << 32) | (*lo as u64)),
        _ => None,
    }
}

fn parse_gic_trigger(flags: u32) -> InterruptTrigger {
    match flags & 0xf {
        1 => InterruptTrigger::EdgeRising,
        2 => InterruptTrigger::EdgeFalling,
        4 => InterruptTrigger::LevelHigh,
        8 => InterruptTrigger::LevelLow,
        other => InterruptTrigger::Unknown(other),
    }
}

fn parse_gic_interrupt(cells: &[u32]) -> Option<InterruptInfo> {
    match *cells {
        [0, irq, flags, ..] => Some(InterruptInfo {
            irq: 32 + irq as usize,
            trigger: parse_gic_trigger(flags),
            controller: InterruptControllerKind::Gic,
        }),
        [1, irq, flags, ..] => Some(InterruptInfo {
            irq: 16 + irq as usize,
            trigger: parse_gic_trigger(flags),
            controller: InterruptControllerKind::Gic,
        }),
        [irq, ..] => Some(InterruptInfo {
            irq: irq as usize,
            trigger: InterruptTrigger::Unknown(0),
            controller: InterruptControllerKind::Gic,
        }),
        _ => None,
    }
}

fn parse_plic_interrupt(cells: &[u32]) -> Option<InterruptInfo> {
    match *cells {
        [irq, ..] => Some(InterruptInfo {
            irq: irq as usize,
            trigger: InterruptTrigger::Unknown(0),
            controller: InterruptControllerKind::Plic,
        }),
        _ => None,
    }
}

fn controller_kind_from<'a>(
    compatibles: impl IntoIterator<Item = &'a str>,
) -> InterruptControllerKind {
    let mut kind = InterruptControllerKind::Unknown;
    for compatible in compatibles {
        match compatible {
            "arm,gic-400" | "arm,cortex-a15-gic" | "arm,cortex-a7-gic" | "arm,gic-v2"
            | "arm,gic-v3" | "arm,gic-v4" => return InterruptControllerKind::Gic,
            "sifive,plic-1.0.0" | "riscv,plic0" => kind = InterruptControllerKind::Plic,
            _ => {}
        }
    }
    kind
}

fn controller_kind(node: FdtNode<'_, '_>) -> InterruptControllerKind {
    controller_kind_from(node.compatibles())
}

fn parse_interrupt_by_controller(
    controller: InterruptControllerKind,
    cells: &[u32],
) -> Option<InterruptInfo> {
    match controller {
        InterruptControllerKind::Gic => parse_gic_interrupt(cells),
        InterruptControllerKind::Plic => parse_plic_interrupt(cells),
        _ => None,
    }
}

fn generic_pci_host_in<'b, 'a>(fdt: &'b LinuxFdt<'a>) -> Option<FdtNode<'b, 'a>> {
    fdt.find_compatible("pci-host-ecam-generic")
        .or_else(|| fdt.find_compatible("pci-host-cam-generic"))
}

fn find_node_by_phandle_in<'b, 'a>(fdt: &'b LinuxFdt<'a>, phandle: u32) -> Option<FdtNode<'b, 'a>> {
    fdt.all_nodes().find(|node| {
        property_u32(*node, "phandle").or_else(|| property_u32(*node, "linux,phandle"))
            == Some(phandle)
    })
}

#[cfg(unittest)]
unittest::path_mod_test!(tests_pci, "../../ut-tests/firmware_pci.rs");
