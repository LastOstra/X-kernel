// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Platform services for the shared `virtio::ops_shell::OpsShell`.
//!
//! The queue/IRQ handshake implementation lives in the device crate
//! (`virtio::ops_shell`) so feature-driver unit tests exercise the SAME code
//! as production (equivalence pins, design §9). This file adapts the one
//! platform service the seam must not name (design §purity gate): the DMA
//! capability built from the transport descriptor's firmware view
//! (identity-window restriction, same contract the retired glue RNG branch
//! documented). Constructor call sites live in the activate dispatch arms.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

use driver_base::DriverError;
use driver_os_api::{DeviceDma, DmaInfo, ResError};
use driver_os_api_xkernel::XKernelDeviceDma;

/// net historical depth (pre-c4 kdriver passed QS=64; c4 keeps the value
/// so this knife changes shape, not depth behavior).
#[cfg(feature = "virtio-net")]
pub(crate) const NET_QUEUE_DEPTH: usize = 64;

/// rng golden depth (vendor device/rng.rs QUEUE_SIZE=8).
#[cfg(feature = "virtio-rng")]
pub(crate) const RNG_QUEUE_DEPTH: usize = 8;
/// blk golden depth, re-exported for the shell monomorph (the device
/// crate owns the value: virtio::BLK_QUEUE_SIZE, vendor device/blk.rs:13).
#[cfg(feature = "virtio-blk")]
pub(crate) const BLK_QUEUE_SIZE: u16 = virtio::BLK_QUEUE_SIZE;

/// Zero-hit sentinel for the defensive StaticHal arms.
///
/// The arms stay — a firmware read failure or a non-coherent view must not
/// fail the probe — but every arm counts itself here and warn-once logs its
/// site name. On the coherent platforms this wiring targets, a live run with
/// a nonzero count is a bug; the source-shape test pins both the counter
/// discipline and that the sensor is alive before any zero reading is cited.
static STATIC_HAL_FALLBACKS: AtomicUsize = AtomicUsize::new(0);

/// Classify an optional resolved DMA view for the consumer arms.
///
/// - No view (`None`): the defensive static-HAL arm applies — `Ok(None)`.
/// - A usable identity view builds the device-scoped backend — `Ok(Some(_))`.
/// - An identity view the backend refuses because the endpoint is
///   non-coherent degrades to the static-HAL arm — `Ok(None)`. That arm keeps
///   the device working with extra cache maintenance, the historical behavior
///   on platforms that cannot prove coherency.
/// - A NON-identity window means an unmodeled address translation. The static
///   HAL programs the device with untranslated global bus addresses
///   (`PHYS_BUS_OFFSET`), silently bypassing the translation — corruption,
///   not a slow path. Refuse loudly: `Err`, and the probe fails rather than
///   DMA'ing to the wrong address.
///
/// Every virtio consumer arm routes through this so the degrade decision is
/// one tested rule, not four ad-hoc `match`es that can drift.
pub(crate) fn dma_backend_or_degrade(
    view: Option<DmaInfo>,
) -> Result<Option<virtio::DeviceDmaBackend>, DriverError> {
    let Some(view) = view else {
        return Ok(None);
    };
    match dma_backend_from_view(Some(view)) {
        Ok(backend) => Ok(Some(backend)),
        Err(_) if view.window().is_identity() => Ok(None),
        Err(err) => Err(err),
    }
}

/// Record one StaticHal fallback hit at `site`; warns on the first hit only.
pub(crate) fn note_static_hal_fallback(site: &str) {
    if STATIC_HAL_FALLBACKS.fetch_add(1, Ordering::Relaxed) == 0 {
        log::warn!("virtio: static-HAL fallback hit production path at {site} (must be zero)");
    }
}

#[cfg(unittest)]
pub(crate) fn static_hal_fallback_count() -> usize {
    STATIC_HAL_FALLBACKS.load(Ordering::Relaxed)
}

#[cfg(unittest)]
pub(crate) fn reset_static_hal_fallbacks() {
    STATIC_HAL_FALLBACKS.store(0, Ordering::Relaxed);
}

fn map_dma_config_error(error: ResError) -> DriverError {
    match error {
        ResError::InvalidResource => DriverError::InvalidInput,
        ResError::Unsupported => DriverError::Unsupported,
        ResError::NoMemory => DriverError::NoMemory,
        ResError::Busy | ResError::AlreadyExists => DriverError::ResourceBusy,
        ResError::BadState
        | ResError::NotFound
        | ResError::MappingFailed
        | ResError::Io
        | ResError::Interrupted => DriverError::Io,
    }
}

/// Builds the device-scoped DMA backend from the transport capability's
/// firmware view. Identity-window only: this wiring cannot pin the
/// negotiated DMA mode nor program IOMMU-aware translation (the same
/// consumer restriction the glue RNG branch documents).
pub(crate) fn dma_backend_from_view(
    view: Option<DmaInfo>,
) -> Result<virtio::DeviceDmaBackend, DriverError> {
    let info = view.ok_or(DriverError::Unsupported)?;
    if !info.window().is_identity() {
        return Err(DriverError::Unsupported);
    }
    let capability: Arc<dyn DeviceDma> =
        Arc::new(XKernelDeviceDma::new(info).map_err(map_dma_config_error)?);
    // SAFETY: streaming map/unmap run under the feature driver's request
    // lock (IRQ-safe, non-sleeping); coherent ring allocation happens in
    // sleepable probe context; coherent release is a task-context duty
    // executed by del_vqs before the capability drops.
    Ok(unsafe { virtio::DeviceDmaBackend::new(capability) })
}

unittest::path_mod_test!(
    virtio_device_ops_unittest,
    "../../../ut-tests/virtio_device_ops_unittest.rs"
);
