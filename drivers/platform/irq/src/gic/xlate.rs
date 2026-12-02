// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! GIC interrupt-cell translation owned by the GIC driver.

use arm_gic_driver::{PPI_RANGE, SPI_RANGE};
use fwnode::FwNode;
use kirq::{IrqDomainXlate, IrqHwSpec, IrqTrigger, IrqXlateError};

/// Firmware interrupt type cell: shared peripheral interrupt.
const SPI_TYPE: u32 = 0;
/// Firmware interrupt type cell: private peripheral interrupt.
const PPI_TYPE: u32 = 1;
/// Firmware interrupt type cell: extended SPI, unsupported by this driver.
const ESPI_TYPE: u32 = 2;

/// Failure while decoding legacy GIC interrupt cells.
///
/// This is the controller-domain vocabulary already used by `GicXlate`; the
/// legacy entry reuses it instead of maintaining a parallel error enum.
pub type GicCellError = IrqXlateError;

/// GIC binding translator registered with the GIC IRQ domain.
#[derive(Clone, Copy, Debug, Default)]
pub struct GicXlate;

pub(super) static GIC_XLATE: GicXlate = GicXlate;

impl GicXlate {
    /// Decodes legacy PCI `interrupt-map` cells with the historical `of`
    /// compatibility semantics.
    ///
    /// This entry is intentionally separate from the strict `IrqDomainXlate`
    /// translator. Legacy firmware may carry a bare interrupt number, an
    /// unsupported ESPI type that used to fall through to a bare number, or
    /// reserved trigger bits; those forms retain the old route instead of
    /// silently changing behavior. New domain consumers must use `translate`.
    pub fn decode_legacy_cells(cells: &[u32]) -> Result<IrqHwSpec, GicCellError> {
        match *cells {
            [SPI_TYPE, number, flags, ..] => Ok(IrqHwSpec {
                hwirq: 32 + number as usize,
                trigger: legacy_trigger(flags),
            }),
            [PPI_TYPE, number, flags, ..] => Ok(IrqHwSpec {
                hwirq: 16 + number as usize,
                trigger: legacy_trigger(flags),
            }),
            // Historical fallback: a bare/unknown type cell was treated as a
            // raw hardware number with no trigger information.
            [number, ..] => Ok(IrqHwSpec {
                hwirq: number as usize,
                trigger: IrqTrigger::Unknown(0),
            }),
            [] => Err(GicCellError::Malformed),
        }
    }
}

fn legacy_trigger(flags: u32) -> IrqTrigger {
    match flags & 0xf {
        1 => IrqTrigger::EdgeRising,
        2 => IrqTrigger::EdgeFalling,
        4 => IrqTrigger::LevelHigh,
        8 => IrqTrigger::LevelLow,
        other => IrqTrigger::Unknown(other),
    }
}

/// Returns whether `node` declares one of the GIC compatible strings.
pub fn is_gic_compatible(node: FwNode<'_>) -> bool {
    node.firmware_ids().any(|compatible| {
        matches!(
            compatible,
            "arm,gic-400"
                | "arm,cortex-a15-gic"
                | "arm,cortex-a7-gic"
                | "arm,gic-v2"
                | "arm,gic-v3"
                | "arm,gic-v4"
        )
    })
}

impl IrqDomainXlate for GicXlate {
    fn translate(&self, params: &[u32]) -> Result<IrqHwSpec, IrqXlateError> {
        let &[interrupt_type, number, flags] = params else {
            return Err(IrqXlateError::Malformed);
        };
        let hwirq = match interrupt_type {
            SPI_TYPE => (SPI_RANGE.start as usize)
                .checked_add(number as usize)
                .filter(|hwirq| *hwirq < SPI_RANGE.end as usize)
                .ok_or(IrqXlateError::InvalidHwirq)?,
            PPI_TYPE => (PPI_RANGE.start as usize)
                .checked_add(number as usize)
                .filter(|hwirq| *hwirq < PPI_RANGE.end as usize)
                .ok_or(IrqXlateError::InvalidHwirq)?,
            ESPI_TYPE => return Err(IrqXlateError::Unsupported),
            _ => return Err(IrqXlateError::Malformed),
        };
        Ok(IrqHwSpec {
            hwirq,
            trigger: translate_flags(flags)?,
        })
    }
}

fn translate_flags(flags: u32) -> Result<IrqTrigger, IrqXlateError> {
    match flags & 0xf {
        1 => Ok(IrqTrigger::EdgeRising),
        2 => Ok(IrqTrigger::EdgeFalling),
        4 => Ok(IrqTrigger::LevelHigh),
        8 => Ok(IrqTrigger::LevelLow),
        // The binding declares no trigger; the controller keeps that as unknown
        // instead of inventing a default the firmware did not state.
        0 => Ok(IrqTrigger::Unknown(0)),
        // Multiple or reserved sense bits are not a valid GIC trigger.
        _ => Err(IrqXlateError::Malformed),
    }
}

unittest::path_mod_test!(tests, "../../ut-tests/gic_xlate.rs");
