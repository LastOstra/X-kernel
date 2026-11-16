// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Clock adapter: both directions between the clock capability contract and
//! `kclk`.
//!
//! - [`XKernelClockOp`] is the consumer side: it resolves `(provider id, index)`
//!   through the global `kclk` registry and wraps the handle, so drivers only
//!   ever see `driver_os_api::Clk`.
//! - [`IoMapClkReg`] is the provider side: the clock framework owns no MMIO
//!   mechanism, so a controller driver describes its nodes through
//!   [`ClkRegAccess`]. This implementation stores a validated [`IoMap`] instead
//!   of a raw address, so every access goes through the mapping's bounds and
//!   alignment checks, and the mapping is released by the `Arc` the clock tree
//!   holds when the tree is torn down.

use alloc::sync::Arc;

use driver_os_api::{Clk, ClkConsumer, ClockOp, IoMap, MmioRegion, ResError, ResResult};
use kclk::{ClkError, ClkHandle, ClkRegAccess};

// ---- consumer side: the capability contract over the `kclk` registry ----

/// Host adapter implementing [`ClockOp`] over the `kclk` registry.
///
/// Stateless; the framework owns the long-lived instance.
#[derive(Debug, Default)]
pub struct XKernelClockOp;

impl XKernelClockOp {
    pub const fn new() -> Self {
        Self
    }
}

/// The framework-owned instance (same shape as the MMIO/IRQ/DMA providers).
pub static XKERNEL_CLOCK_OP: XKernelClockOp = XKernelClockOp;

/// Newtype adapting a `kclk` handle to the capability contract's consumer
/// trait (the orphan-rule bridge).
struct KclkConsumer(ClkHandle);

impl ClkConsumer for KclkConsumer {
    fn prepare_enable(&self) -> ResResult {
        self.0.prepare_enable().map_err(map_clk_error)
    }

    fn disable_unprepare(&self) {
        self.0.disable_unprepare();
    }

    fn get_rate(&self) -> u64 {
        self.0.get_rate()
    }

    fn round_rate(&self, hz: u64) -> ResResult<u64> {
        self.0.round_rate(hz).map_err(map_clk_error)
    }

    fn set_rate(&self, hz: u64) -> ResResult<u64> {
        self.0.set_rate(hz).map_err(map_clk_error)
    }

    fn is_enabled(&self) -> bool {
        self.0.is_enabled().unwrap_or(false)
    }
}

fn map_clk_error(error: ClkError) -> ResError {
    match error {
        ClkError::NoProvider | ClkError::NotFound => ResError::NotFound,
        ClkError::NotSupported => ResError::Unsupported,
        ClkError::InvalidRate | ClkError::InvalidParent | ClkError::Aborted => {
            ResError::InvalidResource
        }
        ClkError::InvalidValue => ResError::InvalidResource,
        ClkError::Busy => ResError::Busy,
        ClkError::Io => ResError::Io,
        ClkError::BadState => ResError::BadState,
    }
}

impl ClockOp for XKernelClockOp {
    fn clk_get(&self, provider_id: u32, index: u32) -> ResResult<Clk> {
        let handle = kclk::clk_get_by_index(provider_id, index).map_err(map_clk_error)?;
        Ok(Clk::new(Arc::new(KclkConsumer(handle))))
    }
}

// ---- provider side: register access for register-backed clock nodes ----

/// [`ClkRegAccess`] backed by a mapped register window.
pub struct IoMapClkReg {
    map: IoMap,
}

impl IoMapClkReg {
    /// Wrap an established mapping.
    ///
    /// The mapping already carries the region size and a teardown hook, so the
    /// clock tree inherits both the window bound reported to
    /// [`ClkRegAccess::window_bytes`] and the unmap on drop.
    pub const fn new(map: IoMap) -> Self {
        Self { map }
    }

    /// The mapped region, for probe-time diagnostics.
    pub const fn region(&self) -> MmioRegion {
        self.map.region()
    }
}

impl ClkRegAccess for IoMapClkReg {
    fn reg_read(&self, offset: usize) -> u32 {
        self.map.read32(offset)
    }

    fn reg_write(&self, offset: usize, value: u32) {
        self.map.write32(offset, value);
    }

    fn window_bytes(&self) -> Option<usize> {
        Some(self.map.region().size)
    }
}

unittest::path_mod_test!(tests, "../ut-tests/clk.rs");
