// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

mod support;

use fwnode::FwNodeId;
use rs_fdtree::{FdtNode, LinuxFdt};
use support::Dtb;

fn cells(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

fn fixture() -> Vec<u8> {
    let mut blob = Dtb::new();
    blob.begin("");
    blob.begin("target");
    blob.property("phandle", &cells(&[1]));
    blob.end();
    blob.begin("first");
    blob.property("phandle", &cells(&[2]));
    blob.property("next", &cells(&[1, 0]));
    blob.property("secondary", &cells(&[1, 7]));
    blob.end();
    blob.begin("second");
    blob.property("link", &cells(&[2, 5]));
    blob.end();
    blob.begin("dangling");
    blob.property("dangling", &cells(&[9, 0]));
    blob.end();
    blob.begin("malformed");
    blob.property("malformed", &[0, 0, 0, 1, 0, 0]);
    blob.end();
    blob.end();
    blob.finish()
}

fn node<'b, 'a>(tree: &'b LinuxFdt<'a>, name: &str) -> FdtNode<'b, 'a> {
    tree.all_nodes().find(|node| node.name == name).unwrap()
}

#[test]
fn indexes_references_by_target_and_property() {
    let bytes = fixture();
    let tree = LinuxFdt::new(&bytes).unwrap();
    let index = tree.node_index();
    let phandles = index.phandle_index();
    let target = FwNodeId::new(node(&tree, "target").offset());
    let first = node(&tree, "first");
    let second = node(&tree, "second");

    let next: Vec<_> = phandles.referencers(target, "next", 1).unwrap().collect();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].referrer, FwNodeId::new(first.offset()));
    assert_eq!(next[0].args.get(0), Some(0));

    let secondary: Vec<_> = phandles
        .referencers(target, "secondary", 1)
        .unwrap()
        .collect();
    assert_eq!(secondary.len(), 1);
    assert_eq!(secondary[0].referrer, FwNodeId::new(first.offset()));
    assert_eq!(secondary[0].args.get(0), Some(7));

    let chain: Vec<_> = phandles
        .referencers(FwNodeId::new(first.offset()), "link", 1)
        .unwrap()
        .collect();
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].referrer, FwNodeId::new(second.offset()));
    assert_eq!(chain[0].args.get(0), Some(5));
}

#[test]
fn ignores_dangling_phandles_and_missing_targets() {
    let bytes = fixture();
    let tree = LinuxFdt::new(&bytes).unwrap();
    let index = tree.node_index();
    let phandles = index.phandle_index();
    let target = FwNodeId::new(node(&tree, "target").offset());
    assert_eq!(
        phandles.referencers(target, "dangling", 1).unwrap().count(),
        0
    );
    assert_eq!(
        phandles.referencers(target, "missing", 1).unwrap().count(),
        0
    );
    assert_eq!(
        phandles
            .referencers(FwNodeId::new(u32::MAX), "next", 1)
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn malformed_property_is_reported_instead_of_dropped() {
    let bytes = fixture();
    let tree = LinuxFdt::new(&bytes).unwrap();
    let index = tree.node_index();
    let phandles = index.phandle_index();
    let target = FwNodeId::new(node(&tree, "target").offset());
    match phandles.referencers(target, "malformed", 1) {
        Err(fwnode::FwError::InvalidValue) => {}
        _ => panic!("malformed property must report InvalidValue"),
    }
}

#[test]
fn argument_cell_equal_to_a_phandle_keeps_its_binding_width() {
    let mut blob = Dtb::new();
    blob.begin("");
    blob.begin("target");
    blob.property("phandle", &cells(&[1]));
    blob.end();
    blob.begin("consumer");
    blob.property("msi-parent", &cells(&[1, 1]));
    blob.end();
    blob.end();
    let bytes = blob.finish();
    let tree = LinuxFdt::new(&bytes).unwrap();
    let index = tree.node_index();
    let phandles = index.phandle_index();
    let target = FwNodeId::new(node(&tree, "target").offset());
    let found: Vec<_> = phandles
        .referencers(target, "msi-parent", 1)
        .unwrap()
        .collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].args.get(0), Some(1));
}

#[test]
fn malformed_argument_width_is_reported() {
    for payload in [&[1][..], &[1, 0, 5][..]] {
        let mut blob = Dtb::new();
        blob.begin("");
        blob.begin("target");
        blob.property("phandle", &cells(&[1]));
        blob.end();
        blob.begin("consumer");
        blob.property("msi-parent", &cells(payload));
        blob.end();
        blob.end();
        let bytes = blob.finish();
        let tree = LinuxFdt::new(&bytes).unwrap();
        let index = tree.node_index();
        let phandles = index.phandle_index();
        let target = FwNodeId::new(node(&tree, "target").offset());
        match phandles.referencers(target, "msi-parent", 1) {
            Err(fwnode::FwError::InvalidValue) => {}
            _ => panic!("malformed argument width must report InvalidValue"),
        }
    }
}

#[test]
fn fwnode_backend_exposes_neutral_referencers() {
    use rs_fdtree::DtBackend;

    let bytes = fixture();
    let tree = LinuxFdt::new(&bytes).unwrap();
    let backend = DtBackend::new(tree);
    let root = backend.root().unwrap();
    let target = root
        .descendants()
        .find(|node| node.name() == Some("target"))
        .unwrap();
    let mut seen = Vec::new();
    assert_eq!(
        root.referencers(target.id(), "next", 1, &mut |referencer| {
            seen.push((referencer.referrer, referencer.args.get(0)));
        }),
        Ok(Some(()))
    );
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, Some(0));
}
