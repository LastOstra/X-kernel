// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Allocation-backed node index.
//!
//! The core parser stays allocation-free and rescans the structure block for
//! every offset or phandle lookup. Once the kernel heap exists, this index
//! records the same nodes during one traversal and answers both lookups with
//! a binary search. The stored slices still borrow the immutable blob, so the
//! index adds only the `Vec` metadata.

use alloc::vec::Vec;

#[cfg(feature = "fwnode")]
use fwnode::{FwError, FwNodeId};

#[cfg(feature = "fwnode")]
use crate::Cells;
use crate::{FdtNode, LinuxFdt, node::NodeParts};

/// A device tree plus its nodes in structure order.
///
/// Nodes are collected depth-first, which is also strictly increasing
/// structure-offset order, so offset lookup is a binary search. Phandles are
/// sorted separately and keep the first declaration in firmware order, which
/// matches `LinuxFdt::node_by_phandle`. Malformed or duplicate phandle
/// properties are ignored, as they are by the linear lookup.
pub struct NodeIndex<'a> {
    tree: LinuxFdt<'a>,
    nodes: Vec<NodeParts<'a>>,
    /// `(phandle, node index)`, sorted by phandle.
    phandles: Vec<(u32, usize)>,
    #[cfg(feature = "fwnode")]
    phandle_index: PhandleIndex<'a>,
}

#[cfg(feature = "fwnode")]
struct RawReference<'a> {
    referrer: usize,
    target: u32,
    property: &'a str,
    cells: Cells<'a>,
    offset_cells: usize,
}

#[cfg(feature = "fwnode")]
struct PhandleReference<'a> {
    referrer: usize,
    target: usize,
    property: &'a str,
    cells: Cells<'a>,
    offset_cells: usize,
}

/// Reverse index for one phandle property: target node + property -> referrers.
///
/// This is built from the same single node traversal as [`NodeIndex`]. It
/// recognizes only the device-tree phandle primitive; binding-specific cell
/// widths remain the caller's responsibility. `referencers` takes the
/// caller's argument width and returns exactly that many raw cells after each
/// phandle occurrence. A malformed property is reported as InvalidValue rather
/// than silently disappearing from the reverse index.
#[cfg(feature = "fwnode")]
pub struct PhandleIndex<'a> {
    references: Vec<PhandleReference<'a>>,
    /// Node structure offsets in index order, for target-node lookup.
    offsets: Vec<u32>,
    /// Properties whose payload could not be interpreted as complete cells.
    malformed_properties: Vec<&'a str>,
}

/// One referrer returned by [`PhandleIndex::referencers`].
#[cfg(feature = "fwnode")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhandleReferencer<'a> {
    /// Node that contains the referencing property.
    pub referrer: FwNodeId,
    /// Raw cells following the phandle occurrence.
    pub args: Cells<'a>,
}

#[cfg(feature = "fwnode")]
impl<'a> PhandleIndex<'a> {
    /// Iterates referrers of `target` through `property`, in firmware order.
    ///
    /// Dangling phandles are omitted. A missing target or property yields an
    /// empty iterator. The query is backed by a binary search over the
    /// traversal-time reverse index; it does not rescan the tree.
    pub fn referencers(
        &self,
        target: FwNodeId,
        property: &str,
        arg_cells: usize,
    ) -> Result<impl Iterator<Item = PhandleReferencer<'a>> + '_, FwError> {
        if self.malformed_properties.contains(&property) {
            return Err(FwError::InvalidValue);
        }
        let (start, end) = match self
            .offsets
            .binary_search_by_key(&target.raw(), |offset| *offset)
        {
            Ok(target) => (
                self.references.partition_point(|reference| {
                    (reference.target, reference.property) < (target, property)
                }),
                self.references.partition_point(|reference| {
                    (reference.target, reference.property) <= (target, property)
                }),
            ),
            Err(_) => (0, 0),
        };
        let mut referencers = Vec::new();
        for reference in &self.references[start..end] {
            if !self.is_aligned_reference(reference, arg_cells)? {
                continue;
            }
            let Some(args) = reference.cells.slice(reference.offset_cells + 1, arg_cells) else {
                return Err(FwError::InvalidValue);
            };
            referencers.push(PhandleReferencer {
                referrer: FwNodeId::new(self.offsets[reference.referrer]),
                args,
            });
        }
        Ok(referencers.into_iter())
    }

    fn is_aligned_reference(
        &self,
        reference: &PhandleReference<'a>,
        arg_cells: usize,
    ) -> Result<bool, FwError> {
        let mut offset = 0;
        let mut matched = false;
        loop {
            let Some(entry) = self.references.iter().find(|candidate| {
                candidate.referrer == reference.referrer
                    && candidate.property == reference.property
                    && candidate.cells == reference.cells
                    && candidate.offset_cells == offset
            }) else {
                return Err(FwError::InvalidValue);
            };
            if entry.offset_cells == reference.offset_cells {
                matched = true;
            }
            let next = offset
                .checked_add(1)
                .and_then(|offset| offset.checked_add(arg_cells))
                .ok_or(FwError::InvalidValue)?;
            if next > reference.cells.len() {
                return Err(FwError::InvalidValue);
            }
            if next == reference.cells.len() {
                return Ok(matched);
            }
            offset = next;
        }
    }
}

impl<'a> NodeIndex<'a> {
    /// Traverses `tree` once and indexes every node.
    ///
    /// Allocates the index metadata. The tree itself is copied, so the index
    /// remains valid for as long as the borrowed blob does.
    pub fn new(tree: LinuxFdt<'a>) -> Self {
        let mut nodes = Vec::new();
        let mut phandles = Vec::new();
        #[cfg(feature = "fwnode")]
        let mut raw_references = Vec::new();
        #[cfg(feature = "fwnode")]
        let mut malformed_properties = Vec::new();
        for node in tree.all_nodes() {
            let index = nodes.len();
            if let Ok(phandle) = node.phandle()
                && phandle != 0
                && phandle != u32::MAX
            {
                phandles.push((phandle, index));
            }
            #[cfg(feature = "fwnode")]
            for property in node.properties() {
                let Ok(cells) = Cells::from_bytes(property.value) else {
                    malformed_properties.push(property.name);
                    continue;
                };
                for offset_cells in 0..cells.len() {
                    let Some(target) = cells.get(offset_cells) else {
                        continue;
                    };
                    if target == 0 || target == u32::MAX {
                        continue;
                    }
                    raw_references.push(RawReference {
                        referrer: index,
                        target,
                        property: property.name,
                        cells,
                        offset_cells,
                    });
                }
            }
            nodes.push(node.parts());
        }
        // Stable sort plus first-wins dedup preserves firmware order among
        // nodes that (incorrectly) declare the same phandle.
        phandles.sort_by_key(|&(phandle, _)| phandle);
        phandles.dedup_by_key(|entry| entry.0);
        #[cfg(feature = "fwnode")]
        let phandle_index = {
            let mut references = Vec::new();
            for raw in raw_references {
                let Ok(position) =
                    phandles.binary_search_by_key(&raw.target, |&(phandle, _)| phandle)
                else {
                    continue;
                };
                references.push(PhandleReference {
                    referrer: raw.referrer,
                    target: phandles[position].1,
                    property: raw.property,
                    cells: raw.cells,
                    offset_cells: raw.offset_cells,
                });
            }
            references.sort_by_key(|reference| {
                (reference.target, reference.property, reference.referrer)
            });
            let offsets = nodes.iter().map(|node| node.offset).collect();
            PhandleIndex {
                references,
                offsets,
                malformed_properties,
            }
        };
        Self {
            tree,
            nodes,
            phandles,
            #[cfg(feature = "fwnode")]
            phandle_index,
        }
    }

    /// Returns the indexed tree.
    pub fn tree(&self) -> LinuxFdt<'a> {
        self.tree
    }

    /// Returns the number of indexed nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns whether the tree has no nodes (it always has a root).
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns the node at a structure-block offset.
    pub fn node_by_offset(&self, offset: u32) -> Option<FdtNode<'_, 'a>> {
        let index = self
            .nodes
            .binary_search_by_key(&offset, |node| node.offset)
            .ok()?;
        Some(self.node(index))
    }

    /// Returns the node named by `phandle`, honoring the legacy
    /// `linux,phandle`.
    ///
    /// Zero and `u32::MAX` do not name a node.
    pub fn node_by_phandle(&self, phandle: u32) -> Option<FdtNode<'_, 'a>> {
        if phandle == 0 || phandle == u32::MAX {
            return None;
        }
        let index = self
            .phandles
            .binary_search_by_key(&phandle, |&(candidate, _)| candidate)
            .ok()?;
        Some(self.node(self.phandles[index].1))
    }

    /// Iterates indexed nodes in firmware order.
    pub fn nodes(&self) -> impl Iterator<Item = FdtNode<'_, 'a>> + '_ {
        (0..self.nodes.len()).map(|index| self.node(index))
    }

    /// Returns the phandle-reference index built during this node traversal.
    #[cfg(feature = "fwnode")]
    pub fn phandle_index(&self) -> &PhandleIndex<'a> {
        &self.phandle_index
    }

    fn node(&self, index: usize) -> FdtNode<'_, 'a> {
        FdtNode::from_parts(&self.tree, self.nodes[index])
    }
}
