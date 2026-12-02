// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::{vec, vec::Vec};

use fwnode::{
    FwError, FwMmioResource, FwNode, FwNodeId, FwNodeOps, FwParams, FwProperty, FwPropertyValue,
    FwReference, FwReferencer,
};
use unittest::{assert, assert_eq, def_test};

use super::{ItsCapabilities, ItsDiscovery, ItsMalformed, ItsUnsupported};

const ROOT: u32 = 1;
const GIC: u32 = 2;
const ITS: u32 = 3;
const CONSUMER_A: u32 = 4;
const CONSUMER_B: u32 = 5;

struct FakeProperty {
    name: &'static str,
    value: FwPropertyValue<'static>,
}

struct FakeNode {
    id: u32,
    name: &'static str,
    parent: Option<u32>,
    children: Vec<u32>,
    compatibles: Vec<&'static str>,
    available: bool,
    mmio: Option<(u64, u64)>,
    properties: Vec<FakeProperty>,
}

struct FakeBackend {
    nodes: Vec<FakeNode>,
    referrers: Vec<(u32, u32)>,
    referencer_error: bool,
}

impl FakeBackend {
    fn new(nodes: Vec<FakeNode>) -> Self {
        Self {
            nodes,
            referrers: Vec::new(),
            referencer_error: false,
        }
    }

    fn node(&self, id: FwNodeId) -> Option<&FakeNode> {
        self.nodes.iter().find(|node| node.id == id.raw())
    }

    fn node_id(&self, id: u32) -> FwNodeId {
        FwNodeId::new(id)
    }
}

impl<'s> FwNodeOps<'s> for FakeBackend {
    fn name(&self, id: FwNodeId) -> Option<&'s str> {
        Some(self.node(id)?.name)
    }

    fn parent(&self, id: FwNodeId) -> Option<FwNodeId> {
        self.node(id)?.parent.map(|parent| self.node_id(parent))
    }

    fn first_child(&self, id: FwNodeId) -> Option<FwNodeId> {
        self.node(id)?
            .children
            .first()
            .copied()
            .map(|child| self.node_id(child))
    }

    fn next_sibling(&self, id: FwNodeId) -> Option<FwNodeId> {
        let node = self.node(id)?;
        let parent = node.parent?;
        let siblings = &self.node(self.node_id(parent))?.children;
        let index = siblings
            .iter()
            .position(|candidate| *candidate == node.id)?;
        siblings
            .get(index + 1)
            .copied()
            .map(|sibling| self.node_id(sibling))
    }

    fn is_available(&self, id: FwNodeId) -> Result<bool, FwError> {
        Ok(self.node(id).ok_or(FwError::InvalidNode)?.available)
    }

    fn is_interrupt_controller(&self, id: FwNodeId) -> Result<bool, FwError> {
        let node = self.node(id).ok_or(FwError::InvalidNode)?;
        Ok(node.compatibles.iter().any(|id| id.starts_with("arm,gic")))
    }

    fn firmware_id(&self, id: FwNodeId, index: usize) -> Option<&'s str> {
        self.node(id)?.compatibles.get(index).copied()
    }

    fn property(&self, id: FwNodeId, name: &str) -> Result<Option<FwProperty<'s>>, FwError> {
        let node = self.node(id).ok_or(FwError::InvalidNode)?;
        Ok(node
            .properties
            .iter()
            .find(|property| property.name == name)
            .map(|property| FwProperty {
                name: property.name,
                value: property.value,
            }))
    }

    fn mmio_resource(
        &self,
        id: FwNodeId,
        index: usize,
    ) -> Result<Option<FwMmioResource<'s>>, FwError> {
        let node = self.node(id).ok_or(FwError::InvalidNode)?;
        if index != 0 {
            return Ok(None);
        }
        Ok(node.mmio.map(|(base, size)| FwMmioResource {
            base,
            size,
            name: None,
        }))
    }

    fn irq_spec(
        &self,
        _id: FwNodeId,
        _index: usize,
    ) -> Result<Option<fwnode::FwIrqSpec<'s>>, FwError> {
        Ok(None)
    }

    fn reference(
        &self,
        _id: FwNodeId,
        _property: &str,
        _index: usize,
        _arg_cells: usize,
    ) -> Result<Option<FwReference<'s>>, FwError> {
        Ok(None)
    }

    fn referencers(
        &self,
        target: FwNodeId,
        property: &str,
        _arg_cells: usize,
        visitor: &mut dyn FnMut(FwReferencer),
    ) -> Result<Option<()>, FwError> {
        if target.raw() != ITS || property != "msi-parent" {
            return Ok(Some(()));
        }
        if self.referencer_error {
            return Err(FwError::InvalidValue);
        }
        for (referrer, cell) in self.referrers.iter().copied() {
            let Ok(args) = FwParams::new(&[cell]) else {
                continue;
            };
            visitor(FwReferencer {
                referrer: self.node_id(referrer),
                args,
            });
        }
        Ok(Some(()))
    }
}

fn node(
    id: u32,
    name: &'static str,
    parent: Option<u32>,
    children: Vec<u32>,
    compatibles: Vec<&'static str>,
) -> FakeNode {
    FakeNode {
        id,
        name,
        parent,
        children,
        compatibles,
        available: true,
        mmio: None,
        properties: Vec::new(),
    }
}

fn gic(children: Vec<u32>) -> FakeNode {
    node(
        GIC,
        "intc@8000000",
        Some(ROOT),
        children,
        vec!["arm,gic-v3"],
    )
}

fn its(children: Vec<u32>, mmio: Option<(u64, u64)>, msi_cells: Option<u32>) -> FakeNode {
    let mut node = node(
        ITS,
        "its@8080000",
        Some(GIC),
        children,
        vec!["arm,gic-v3-its"],
    );
    node.mmio = mmio;
    if let Some(msi_cells) = msi_cells {
        node.properties.push(FakeProperty {
            name: "#msi-cells",
            value: FwPropertyValue::U32(msi_cells),
        });
    }
    node
}

fn discover(backend: &FakeBackend) -> ItsDiscovery {
    super::discover(FwNode::new(backend, FwNodeId::new(ROOT)))
}

fn valid_backend() -> FakeBackend {
    FakeBackend::new(vec![
        node(ROOT, "/", None, vec![GIC, CONSUMER_A, CONSUMER_B], vec![]),
        gic(vec![ITS]),
        its(vec![], Some((0x8080000, 0x20000)), Some(1)),
        node(CONSUMER_A, "pcie@10000000", Some(ROOT), vec![], vec![]),
        node(CONSUMER_B, "emmc@9000000", Some(ROOT), vec![], vec![]),
    ])
}

#[def_test]
fn absent_when_no_its_node_exists() {
    let backend = FakeBackend::new(vec![node(ROOT, "/", None, vec![GIC], vec![]), gic(vec![])]);
    assert_eq!(discover(&backend), ItsDiscovery::Absent);
}

#[def_test]
fn malformed_when_reg_is_missing_or_too_small() {
    for mmio in [None, Some((0x8080000, 0x100))] {
        let backend = FakeBackend::new(vec![
            node(ROOT, "/", None, vec![GIC], vec![]),
            gic(vec![ITS]),
            its(vec![], mmio, Some(1)),
        ]);
        let expected = if mmio.is_none() {
            ItsMalformed::MissingRegisters
        } else {
            ItsMalformed::InvalidRegisters
        };
        assert_eq!(discover(&backend), ItsDiscovery::Malformed(expected));
    }
}

#[def_test]
fn malformed_when_msi_cells_is_missing_or_not_one() {
    for msi_cells in [None, Some(0), Some(2)] {
        let backend = FakeBackend::new(vec![
            node(ROOT, "/", None, vec![GIC], vec![]),
            gic(vec![ITS]),
            its(vec![], Some((0x8080000, 0x20000)), msi_cells),
        ]);
        let expected = if msi_cells.is_none() {
            ItsMalformed::MissingMsiCells
        } else {
            ItsMalformed::InvalidMsiCells
        };
        assert_eq!(discover(&backend), ItsDiscovery::Malformed(expected));
    }
}

#[def_test]
fn multiple_its_nodes_are_unsupported() {
    let mut second = its(vec![], Some((0x80a0000, 0x20000)), Some(1));
    second.id = 6;
    second.name = "its@80a0000";
    let backend = FakeBackend::new(vec![
        node(ROOT, "/", None, vec![GIC], vec![]),
        gic(vec![ITS, 6]),
        its(vec![], Some((0x8080000, 0x20000)), Some(1)),
        second,
    ]);
    assert_eq!(
        discover(&backend),
        ItsDiscovery::Unsupported(ItsUnsupported::MultipleIts)
    );
}

#[def_test]
fn missing_gic_parent_is_unsupported() {
    let mut orphan = its(vec![], Some((0x8080000, 0x20000)), Some(1));
    orphan.parent = None;
    let backend = FakeBackend::new(vec![node(ROOT, "/", None, vec![ITS], vec![]), orphan]);
    assert_eq!(
        discover(&backend),
        ItsDiscovery::Unsupported(ItsUnsupported::MissingGicParent)
    );
}

#[def_test]
fn neutral_referencers_record_msi_parent_consumers() {
    let mut backend = valid_backend();
    backend.referrers = vec![(CONSUMER_A, 0), (CONSUMER_B, 7)];
    match discover(&backend) {
        ItsDiscovery::Present(descriptor) => {
            assert_eq!(descriptor.base, 0x8080000);
            assert_eq!(descriptor.size_bytes, 0x20000);
            assert_eq!(descriptor.gicd, FwNodeId::new(GIC));
            assert_eq!(descriptor.msi_cells, 1);
            assert_eq!(descriptor.consumer_count, 2);
            assert_eq!(descriptor.consumers[0].unwrap().cell, 0);
            assert_eq!(descriptor.consumers[1].unwrap().cell, 7);
        }
        other => panic!("expected present ITS, got {other:?}"),
    }
}

#[def_test]
fn disabled_second_its_is_not_a_multiple_its_error() {
    let mut second = its(vec![], Some((0x80a0000, 0x20000)), Some(1));
    second.id = 6;
    second.name = "its@80a0000";
    second.available = false;
    let backend = FakeBackend::new(vec![
        node(ROOT, "/", None, vec![GIC], vec![]),
        gic(vec![ITS, 6]),
        its(vec![], Some((0x8080000, 0x20000)), Some(1)),
        second,
    ]);
    assert!(matches!(discover(&backend), ItsDiscovery::Present(_)));
}

#[def_test]
fn malformed_referencer_is_reported() {
    let mut backend = valid_backend();
    backend.referencer_error = true;
    assert_eq!(
        discover(&backend),
        ItsDiscovery::Malformed(ItsMalformed::Consumer(FwError::InvalidValue))
    );
}

#[def_test]
fn capability_fields_decode_from_read_only_registers() {
    let typer = (9u64 << 13) | (11u64 << 8) | (4u64 << 4) | 1 | (1 << 19) | (3 << 24);
    let capabilities = ItsCapabilities::from_registers(0x8000_0003, 0x4a12_3100, typer, 1);
    assert_eq!(capabilities.product_id, 0x4a);
    assert_eq!(capabilities.variant, 2);
    assert_eq!(capabilities.revision, 3);
    assert_eq!(capabilities.device_id_bits, 10);
    assert_eq!(capabilities.event_id_bits, 12);
    assert_eq!(capabilities.itt_entry_size, 5);
    assert_eq!(capabilities.collections, 3);
    assert!(capabilities.supports_physical_lpis);
    assert!(capabilities.uses_physical_collection_target);
    assert!(capabilities.command_queue_stalled);
}

#[def_test]
fn its_xlate_uses_the_evtid_range_and_unknown_trigger() {
    use kirq::IrqDomainXlate;

    let xlate = crate::gic::its::ItsXlate::for_test(65536);
    assert_eq!(
        xlate.translate(&[0]),
        Ok(kirq::IrqHwSpec {
            hwirq: 8192,
            trigger: kirq::IrqTrigger::Unknown(0),
        })
    );
    assert_eq!(xlate.translate(&[]), Err(kirq::IrqXlateError::Malformed));
    assert_eq!(
        xlate.translate(&[57344]),
        Err(kirq::IrqXlateError::InvalidHwirq)
    );
}

#[def_test]
fn its_domain_state_shell_transitions_are_explicit() {
    if let Some(domain) = crate::gic::its::registered_domain() {
        assert_eq!(domain.state(), crate::gic::its::ItsDomainState::Unbound);
        assert!(domain.bind(7).is_ok());
        assert_eq!(
            domain.state(),
            crate::gic::its::ItsDomainState::Bound { devid: 7 }
        );
        assert!(domain.activate().is_ok());
        assert_eq!(domain.state(), crate::gic::its::ItsDomainState::Active);
        assert!(domain.teardown().is_ok());
        assert_eq!(domain.state(), crate::gic::its::ItsDomainState::Teardown);
    }
}

#[def_test]
fn typer_field_positions_match_the_linux_masks_not_the_neighbor_shift_variant() {
    // Deliberately choose values where the Linux GITS_TYPER positions disagree
    // with the [28:24]/[20:16] variant. Linux masks are:
    //   EventID [12:8], DeviceID [17:13], HCC [31:24], ITT [7:4], PTA [19].
    let typer = (0x1f_u64 << 8)      // EventID width - 1 = 31 -> 32
        | (0x0e_u64 << 13)          // DeviceID width - 1 = 14 -> 15
        | (0x05_u64 << 24)          // HCC raw 5
        | (0x0b_u64 << 4)           // ITT entry size - 1 = 11 -> 12
        | (1_u64 << 19)             // PTA
        | 1; // PhysicalLPIs
    let capabilities = ItsCapabilities::from_registers(0, 0, typer, 0);
    assert_eq!(capabilities.event_id_bits, 32);
    assert_eq!(capabilities.device_id_bits, 15);
    assert_eq!(capabilities.collections, 5);
    assert_eq!(capabilities.itt_entry_size, 12);
    assert!(capabilities.uses_physical_collection_target);
    assert!(capabilities.supports_physical_lpis);
}
