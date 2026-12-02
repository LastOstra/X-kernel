// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! GIC redistributor LPI table programming.
//!
//! B2c establishes the property/pending table windows and verifies their
//! BASER readbacks. LPI enablement per line and the IRQ flow remain B2d.

/// Failure while programming the redistributor LPI tables.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LpiTableError {
    /// The GICv3 backend has not been initialized.
    GicNotReady,
    /// A redistributor rejected the table write/readback or bounded RWP wait.
    Rejected(&'static str),
}

/// Programs every redistributor's physical LPI table windows.
///
/// The property table is shared, while each redistributor gets its own pending
/// table slot in the contiguous `pending_stride` allocation. No LPI property
/// entry is enabled here.
pub(super) fn configure(
    property_phys: u64,
    property_id_bits: u8,
    pending_phys: u64,
    pending_stride: usize,
) -> Result<(), LpiTableError> {
    super::gicv3::init_lpi_tables(
        property_phys,
        property_id_bits,
        pending_phys,
        pending_stride,
    )
}
