// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Forward `(before, phandle, after)` map-tuple parsing.

use crate::{Cells, FdtNode};

/// Fixed cell widths for a forward map entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MapTupleLayout {
    /// Cells before the phandle.
    pub before_cells: usize,
    /// Cells after the phandle.
    pub after_cells: usize,
}

/// One parsed forward map entry.
#[derive(Clone, Copy, Debug)]
pub struct MapTupleEntry<'b, 'a>
where
    'a: 'b,
{
    /// Resolved target node.
    pub target: FdtNode<'b, 'a>,
    /// Leading cells, in firmware order.
    pub before: Cells<'a>,
    /// Following cells, in firmware order.
    pub after: Cells<'a>,
}

/// Malformed map-tuple sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapTupleError {
    /// The property is not an exact sequence of `before + phandle + after`
    /// cells.
    InvalidEncoding,
    /// A phandle does not resolve to a node.
    UnresolvedPhandle(u32),
}

/// Iterator over a validated forward map property.
pub struct MapTuple<'b, 'a, R>
where
    'a: 'b,
{
    cells: Cells<'a>,
    layout: MapTupleLayout,
    offset: usize,
    resolve: R,
    _lifetime: core::marker::PhantomData<&'b ()>,
}

/// Creates a forward map-tuple iterator.
///
/// The complete property must be an exact multiple of the declared stride;
/// trailing cells are rejected before iteration.
///
/// # Errors
///
/// Returns [`MapTupleError::InvalidEncoding`] when the length is not an exact
/// multiple of `before_cells + 1 + after_cells`.
pub fn map_tuples<'b, 'a, R>(
    cells: Cells<'a>,
    layout: MapTupleLayout,
    resolve: R,
) -> Result<MapTuple<'b, 'a, R>, MapTupleError>
where
    'a: 'b,
    R: FnMut(u32) -> Option<FdtNode<'b, 'a>>,
{
    let stride = layout
        .before_cells
        .checked_add(1)
        .and_then(|value| value.checked_add(layout.after_cells))
        .ok_or(MapTupleError::InvalidEncoding)?;
    if !cells.len().is_multiple_of(stride) {
        return Err(MapTupleError::InvalidEncoding);
    }
    Ok(MapTuple {
        cells,
        layout,
        offset: 0,
        resolve,
        _lifetime: core::marker::PhantomData,
    })
}

impl<'b, 'a: 'b, R> Iterator for MapTuple<'b, 'a, R>
where
    R: FnMut(u32) -> Option<FdtNode<'b, 'a>>,
{
    type Item = Result<MapTupleEntry<'b, 'a>, MapTupleError>;

    fn next(&mut self) -> Option<Self::Item> {
        let stride = self.layout.before_cells + 1 + self.layout.after_cells;
        if self.offset >= self.cells.len() {
            return None;
        }
        let phandle_index = self.offset + self.layout.before_cells;
        let Some(phandle) = self.cells.get(phandle_index) else {
            return Some(Err(MapTupleError::InvalidEncoding));
        };
        let target = match (self.resolve)(phandle) {
            Some(target) => target,
            None => return Some(Err(MapTupleError::UnresolvedPhandle(phandle))),
        };
        let before = self
            .cells
            .slice(self.offset, self.layout.before_cells)
            .ok_or(MapTupleError::InvalidEncoding);
        let after_start = phandle_index + 1;
        let after = self
            .cells
            .slice(after_start, self.layout.after_cells)
            .ok_or(MapTupleError::InvalidEncoding);
        self.offset += stride;
        Some(before.and_then(|before| {
            after.map(|after| MapTupleEntry {
                target,
                before,
                after,
            })
        }))
    }
}
