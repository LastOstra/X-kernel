// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! GICv3 ITS firmware discovery and read-only capability probing.
//!
//! This module deliberately stops before MSI-domain registration, LPI
//! allocation, command-queue use and device/stream-id ownership. Its output is
//! a boot-time declaration that still needs hardware validation, not a route.

use arm_gic_driver::v3::{Its, VirtAddr as ItsVirtAddr};
use fwnode::{FwError, FwNode, FwNodeId};
use memaddr::PhysAddr;

const ITS_COMPATIBLE: &str = "arm,gic-v3-its";
/// Minimum ITS frame needed to reach `GITS_TRANSLATER` at 0x10040.
const ITS_MIN_FRAME: u64 = 0x10044;
const MSI_CELLS: u32 = 1;
const MAX_CONSUMERS: usize = 8;
const ITS_IOMAP_NAME: &str = "its";

/// A consumer's `msi-parent` reference to one discovered ITS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ItsConsumer {
    /// The node carrying `msi-parent`.
    pub(super) node: FwNodeId,
    /// The single raw spec cell following the phandle; not translated here.
    pub(super) cell: u32,
}

/// Firmware facts for one supported ITS node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ItsDescriptor {
    pub(super) base: u64,
    pub(super) size_bytes: u64,
    pub(super) gicd: FwNodeId,
    pub(super) msi_cells: u32,
    pub(super) consumers: [Option<ItsConsumer>; MAX_CONSUMERS],
    pub(super) consumer_count: usize,
}

/// A malformed ITS declaration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ItsMalformed {
    /// Availability could not be interpreted.
    Availability(FwError),
    /// `reg` could not be read or translated.
    Registers(FwError),
    /// No `reg` property.
    MissingRegisters,
    /// The first `reg` window is too small for the ITS frame.
    InvalidRegisters,
    /// `#msi-cells` could not be read.
    MsiCells(FwError),
    /// `#msi-cells` is absent.
    MissingMsiCells,
    /// `#msi-cells` is not the GICv3 ITS binding's one cell.
    InvalidMsiCells,
    /// An optional `its-node` reference is malformed or does not name a GIC.
    ItsNode(FwError),
    /// A consumer's `msi-parent` reference is malformed.
    Consumer(FwError),
}

/// A recognized ITS shape this first implementation cannot describe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ItsUnsupported {
    /// More than one ITS node is present.
    MultipleIts,
    /// No structural or declared GICv3 ancestor was found.
    MissingGicParent,
    /// More `msi-parent` consumers than the fixed declaration can retain.
    TooManyConsumers,
}

/// Three-state discovery result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ItsDiscovery {
    /// No enabled `arm,gic-v3-its` node.
    Absent,
    /// A recognized node has an invalid declaration.
    Malformed(ItsMalformed),
    /// A recognized node has an unsupported shape.
    Unsupported(ItsUnsupported),
    /// One usable declaration (still not a route).
    Present(ItsDescriptor),
}

/// Read-only ITS capabilities copied out of `CTLR/IIDR/TYPER/CREADR`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ItsCapabilities {
    pub(super) ctlr: u32,
    pub(super) iidr: u32,
    pub(super) typer: u64,
    pub(super) creadr: u64,
    pub(super) product_id: u8,
    pub(super) variant: u8,
    pub(super) revision: u8,
    pub(super) device_id_bits: u8,
    pub(super) event_id_bits: u8,
    pub(super) itt_entry_size: u8,
    pub(super) collections: u8,
    pub(super) supports_physical_lpis: bool,
    pub(super) uses_physical_collection_target: bool,
    pub(super) command_queue_stalled: bool,
}

impl ItsCapabilities {
    /// Decodes the read-only register subset.
    ///
    /// `IIDR` follows the Linux GICv3 ITS field layout: ProductID [31:24],
    /// Variant [19:16] and Revision [15:12]. `TYPER` supplies device/event
    /// ID widths, ITT entry width, physical-LPI/PTA support and collection
    /// count. The ITS has no dedicated EROR register; command-queue failure
    /// is represented by `CREADR.Stalled`.
    pub(super) const fn from_registers(ctlr: u32, iidr: u32, typer: u64, creadr: u64) -> Self {
        Self {
            ctlr,
            iidr,
            typer,
            creadr,
            product_id: (iidr >> 24) as u8,
            variant: ((iidr >> 16) & 0xf) as u8,
            revision: ((iidr >> 12) & 0xf) as u8,
            device_id_bits: (((typer >> 13) & 0x1f) + 1) as u8,
            event_id_bits: (((typer >> 8) & 0x1f) + 1) as u8,
            itt_entry_size: (((typer >> 4) & 0xf) + 1) as u8,
            collections: ((typer >> 24) & 0xff) as u8,
            supports_physical_lpis: typer & 1 != 0,
            uses_physical_collection_target: typer & (1 << 19) != 0,
            command_queue_stalled: creadr & 1 != 0,
        }
    }
}

/// A probe failure after firmware discovery succeeded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ItsProbeError {
    /// The ITS register frame could not be mapped.
    Mapping,
}

fn is_gic_node(node: FwNode<'_>) -> bool {
    node.firmware_ids()
        .any(super::firmware::is_gicv3_compatible)
}

fn read_its_node(node: FwNode<'_>) -> Result<Option<FwNode<'_>>, ItsMalformed> {
    let Some(_) = node.property("its-node").map_err(ItsMalformed::ItsNode)? else {
        return Ok(None);
    };
    let reference = node
        .reference("its-node", 0, 0)
        .map_err(ItsMalformed::ItsNode)?
        .ok_or(ItsMalformed::ItsNode(FwError::InvalidValue))?;
    Ok(Some(reference.node))
}

fn gic_parent(node: FwNode<'_>) -> Option<FwNode<'_>> {
    let mut parent = node.parent();
    while let Some(candidate) = parent {
        if is_gic_node(candidate) {
            return Some(candidate);
        }
        parent = candidate.parent();
    }
    None
}

fn read_consumers(
    its: FwNode<'_>,
    cells: u32,
) -> Result<([Option<ItsConsumer>; MAX_CONSUMERS], usize), ItsMalformed> {
    let mut consumers = [None; MAX_CONSUMERS];
    let mut count = 0;
    let mut error = None;
    let mut visit = |referencer: fwnode::FwReferencer| {
        if error.is_some() {
            return;
        }
        if referencer.args.len() != cells as usize {
            error = Some(ItsMalformed::Consumer(FwError::InvalidValue));
            return;
        }
        if count == MAX_CONSUMERS {
            error = Some(ItsMalformed::Consumer(FwError::BufferTooSmall));
            return;
        }
        consumers[count] = Some(ItsConsumer {
            node: referencer.referrer,
            cell: referencer.args.get(0).unwrap_or(0),
        });
        count += 1;
    };
    let supported = its
        .referencers(its.id(), "msi-parent", cells as usize, &mut visit)
        .map_err(ItsMalformed::Consumer)?;
    if supported.is_none() {
        return Ok((consumers, 0));
    }
    if let Some(error) = error {
        return Err(error);
    }
    Ok((consumers, count))
}

/// Discovers the single supported ITS node below `root`.
///
/// A structural GICv3/GICv4 ancestor is the canonical GICD relation. An
/// optional `its-node` phandle, when present, must resolve to the same kind of
/// controller; it is not used for translation.
pub(super) fn discover(root: FwNode<'_>) -> ItsDiscovery {
    let mut enabled = None;
    let mut enabled_count = 0;
    for candidate in root
        .descendants()
        .filter(|node| node.firmware_ids().any(|id| id == ITS_COMPATIBLE))
    {
        match candidate.is_available() {
            Ok(true) => {
                enabled_count += 1;
                enabled.get_or_insert(candidate);
            }
            Ok(false) => {}
            Err(error) => return ItsDiscovery::Malformed(ItsMalformed::Availability(error)),
        }
    }
    let Some(node) = enabled else {
        return ItsDiscovery::Absent;
    };
    if enabled_count > 1 {
        return ItsDiscovery::Unsupported(ItsUnsupported::MultipleIts);
    }

    let registers = match node.mmio_resource(0) {
        Ok(Some(resource)) => resource,
        Ok(None) => return ItsDiscovery::Malformed(ItsMalformed::MissingRegisters),
        Err(error) => return ItsDiscovery::Malformed(ItsMalformed::Registers(error)),
    };
    if registers.size < ITS_MIN_FRAME || registers.base == 0 {
        return ItsDiscovery::Malformed(ItsMalformed::InvalidRegisters);
    }
    let msi_cells = match node.property("#msi-cells") {
        Ok(Some(property)) => match property.as_u32() {
            Ok(MSI_CELLS) => MSI_CELLS,
            Ok(_) => return ItsDiscovery::Malformed(ItsMalformed::InvalidMsiCells),
            Err(error) => return ItsDiscovery::Malformed(ItsMalformed::MsiCells(error)),
        },
        Ok(None) => return ItsDiscovery::Malformed(ItsMalformed::MissingMsiCells),
        Err(error) => return ItsDiscovery::Malformed(ItsMalformed::MsiCells(error)),
    };

    let declared_gic = match read_its_node(node) {
        Ok(Some(gic)) if is_gic_node(gic) => Some(gic),
        Ok(Some(_)) => {
            return ItsDiscovery::Malformed(ItsMalformed::ItsNode(FwError::InvalidValue));
        }
        Err(error) => return ItsDiscovery::Malformed(error),
        Ok(None) => None,
    };
    let Some(gicd) = declared_gic.or_else(|| gic_parent(node)) else {
        return ItsDiscovery::Unsupported(ItsUnsupported::MissingGicParent);
    };
    let (consumers, consumer_count) = match read_consumers(node, msi_cells) {
        Ok(value) => value,
        Err(ItsMalformed::Consumer(FwError::BufferTooSmall)) => {
            return ItsDiscovery::Unsupported(ItsUnsupported::TooManyConsumers);
        }
        Err(error) => return ItsDiscovery::Malformed(error),
    };

    ItsDiscovery::Present(ItsDescriptor {
        base: registers.base,
        size_bytes: registers.size,
        gicd: gicd.id(),
        msi_cells,
        consumers,
        consumer_count,
    })
}

/// Maps one discovered ITS and copies its read-only capability registers.
///
/// No command queue is built, no LPI is allocated, and no ITS or domain state
/// is published. The mapping remains kernel-lifetime, like other MMIO
/// controller mappings in this backend.
pub(super) fn probe(descriptor: &ItsDescriptor) -> Result<ItsCapabilities, ItsProbeError> {
    let size_bytes = usize::try_from(descriptor.size_bytes).map_err(|_| ItsProbeError::Mapping)?;
    let base = memspace::iomap_device(
        PhysAddr::from_usize(descriptor.base as usize),
        size_bytes,
        ITS_IOMAP_NAME,
    )
    .map_err(|_| ItsProbeError::Mapping)?;
    // SAFETY: `iomap_device` returned a live mapping of the discovered ITS
    // frame. `discover` established that the `reg` base is nonzero, the window
    // is at least `ITS_MIN_FRAME` (covering `GITS_TRANSLATER`), and the node
    // matched `arm,gic-v3-its`; `iomap_device` owns the page mapping for the
    // kernel lifetime. `Its::new` only builds a typed register view over that
    // mapping, and this probe performs reads only.
    let its = unsafe { Its::new(ItsVirtAddr::new(base.into()), descriptor.base) };
    Ok(ItsCapabilities::from_registers(
        its.ctlr(),
        its.iidr(),
        its.typer(),
        its.creadr(),
    ))
}

/// Probes and logs the ITS declaration without making it routable.
pub(super) fn discover_and_report(root: FwNode<'_>) {
    match discover(root) {
        ItsDiscovery::Absent => khal::kprintln!("ITS: absent"),
        ItsDiscovery::Malformed(error) => {
            khal::kprintln!("ITS: malformed declaration: {error:?}")
        }
        ItsDiscovery::Unsupported(error) => {
            khal::kprintln!("ITS: unsupported declaration: {error:?}")
        }
        ItsDiscovery::Present(descriptor) => match probe(&descriptor) {
            Ok(capabilities) => khal::kprintln!(
                "ITS: base={:#x} devbits={} evtbits={} nodes={} product={} variant={} revision={} \
                 collections={} itt_entry={} physical_lpi={} pta={} stalled={}",
                descriptor.base,
                capabilities.device_id_bits,
                capabilities.event_id_bits,
                descriptor.consumer_count,
                capabilities.product_id,
                capabilities.variant,
                capabilities.revision,
                capabilities.collections,
                capabilities.itt_entry_size,
                capabilities.supports_physical_lpis,
                capabilities.uses_physical_collection_target,
                capabilities.command_queue_stalled,
            ),
            Err(error) => khal::kprintln!(
                "ITS: base={:#x} nodes={} probe failed: {error:?}",
                descriptor.base,
                descriptor.consumer_count
            ),
        },
    }
}

unittest::path_mod_test!(tests, "../../ut-tests/gic_its.rs");
