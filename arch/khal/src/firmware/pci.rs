// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Device-tree PCI host filler and legacy INTx routing.
//!
//! Neutral bus types live in `pci-base`; this module parses DT properties into
//! those types. `host_id` preserves the host node identity so MSI mapping does
//! not have to search for the host a second time.

use fwnode::FwNodeId;
use pci_base::{
    PciBusRange, PciConfigWindow, PciHostBridge, PciHostCam, PciHostSource, PciWindow, PciWindows,
};
use rs_fdtree::{FdtNode, LinuxFdt};

/// Raw legacy INTx binding produced by the DT filler.
///
/// The filler deliberately does not decode controller cells; controller
/// drivers interpret them through their own domain translator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciIntxSpec {
    /// Controller node referenced by `interrupt-map`.
    pub controller: FwNodeId,
    cells: [u32; Self::CAPACITY],
    cell_count: usize,
}

impl PciIntxSpec {
    /// Maximum raw cells carried by one parent interrupt specifier.
    pub const CAPACITY: usize = 16;

    /// Returns the controller's interrupt cells after its address cells.
    pub fn cells(&self) -> &[u32] {
        &self.cells[..self.cell_count]
    }
}

/// Returns the first generic PCI host bridge in `fdt`.
pub(super) fn host_info(fdt: &LinuxFdt<'_>) -> Option<PciHostBridge> {
    let node = generic_pci_host_in(fdt)?;
    let cam = if node.is_compatible("pci-host-cam-generic") {
        PciHostCam::Cam
    } else {
        PciHostCam::Ecam
    };
    let reg = node.reg()?.next()?;
    let [bus_start, bus_end] = property_u32_cells::<2>(node, "bus-range").unwrap_or([0, 0xff]);
    Some(PciHostBridge {
        host_id: Some(FwNodeId::new(node.offset())),
        source: PciHostSource::DeviceTree,
        cam,
        config: PciConfigWindow {
            base: reg.starting_address as usize as u64,
            size: reg.size as u64,
        },
        bus: PciBusRange {
            start: bus_start as u8,
            end: bus_end as u8,
        },
        windows: PciWindows::new(),
        swizzle_irq: None,
    })
}

/// Returns the host bridge's preferred memory window from `ranges`.
pub(super) fn non_prefetchable_mem_range(fdt: &LinuxFdt<'_>) -> Option<PciWindow> {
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
        let range = PciWindow {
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
) -> Option<PciIntxSpec> {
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

        let interrupt_cells = &parent[parent_address_cells..parent_total_cells];
        let mut cells = [0u32; PciIntxSpec::CAPACITY];
        cells[..interrupt_cells.len()].copy_from_slice(interrupt_cells);
        return Some(PciIntxSpec {
            controller: FwNodeId::new(controller_node.offset()),
            cells,
            cell_count: interrupt_cells.len(),
        });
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
