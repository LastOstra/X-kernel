// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! MMIO function activation and class dispatch (design §2.1/§3/§5.1).
//!
//! The function-side probe path: dependency edge first, capability type
//! check second (fail-closed), then construction of the concrete device
//! over a transport lease. PCI activation stays in `mod.rs` until its own
//! extraction step.

use driver_base::{DeviceKind, DriverError, DriverResult};
use driver_os_api::{DmaInfo, IrqResource};
// `DeviceLocation` is referenced only by the virtio-rng dispatch arm.
#[cfg(feature = "virtio-rng")]
use kdevice::DeviceLocation;

use super::{VirtioBindingData, capability::capability_for_supplier};
/// Activate a platform VirtIO function through its transport's capability.
///
/// A function descriptor is constructed without MMIO resources: every register
/// access goes through the transport-owned [`TransportLease`] after the
/// dependency edge reaches Ready. The type check happens against the
/// capability's recorded device type, so a wrong candidate never opens the
/// transport (whose `Drop` resets the device) and never touches registers.
///
/// Fail-closed contract: a function descriptor that still carries an MMIO
/// resource would let the probe claim the transport range directly, bypassing
/// the transport/function split. That is an invariant violation, never a
/// production state, so it returns `BadState` instead of mapping anything.
pub(super) fn activate_virtio_mmio(
    ctx: &kdevice::ProbeContext<'_>,
    device_kind: DeviceKind,
    vtype: u32,
) -> DriverResult<VirtioBindingData> {
    let device = ctx.device();
    if device.first_mmio().is_some() {
        log::warn!(
            "virtio {device_kind:?} at {:?}: function descriptor carries MMIO; refusing to claim \
             the transport range directly",
            device.location()
        );
        return Err(DriverError::BadState);
    }
    let supplier = ctx.parent_supplier().ok_or(DriverError::InvalidInput)?;
    match ctx.add_dependency(supplier.clone())? {
        kdevice::DependencyResult::Ready => {}
        kdevice::DependencyResult::Waiting => return Err(DriverError::Deferred),
    }
    // A `Ready` edge means the transport is bound, and transport bind inserts
    // the capability before returning, so a miss here is an invariant
    // violation, not a retry condition. Reporting `Deferred` would launder the
    // violation into unbounded requeue (the M1 contract forbids it): fail
    // closed with `BadState` per design §6.1.
    let capability = capability_for_supplier(&supplier).ok_or(DriverError::BadState)?;
    if capability.device_type() != vtype {
        log::debug!(
            "virtio {device_kind:?} at {:?}: transport capability type {} is not virtio type \
             {vtype}",
            device.location(),
            capability.device_type()
        );
        return Err(DriverError::Unsupported);
    }
    dispatch_virtio_try_new(
        ctx,
        device_kind,
        capability.lease(),
        capability.irq(),
        capability.dma_view(),
    )
}

/// Selects the RNG DMA construction path (design §3).
///
/// An MMIO function descriptor carries no resources of its own: its DMA view
/// arrives through the transport capability. A PCI endpoint carries its own
/// descriptor view and uses it through the same `Some` arm; `Ok(None)`
/// remains only for a PCI endpoint whose firmware read failed (defensive
/// arm, counted at use). An MMIO function
/// without a resolved view is refused — the round-2 regression read the
/// resource-less function descriptor here and silently returned
/// `Unsupported` for every MMIO RNG. This helper is the only consumer of the
/// dispatch's `dma_view` parameter; bypassing it makes the helper dead code,
/// which the denied `dead_code` lint turns into a build failure.
#[cfg(feature = "virtio-rng")]
pub(super) fn rng_dma_view(
    location: &DeviceLocation,
    dma_view: Option<DmaInfo>,
) -> Result<Option<DmaInfo>, DriverError> {
    match (location, dma_view) {
        // A PCI endpoint without a view means its firmware read failed:
        // it keeps the legacy constructor (defensive arm, counted at use).
        (DeviceLocation::Pci { .. }, None) => Ok(None),
        (_, Some(info)) => Ok(Some(info)),
        (_, None) => {
            log::warn!("virtio-rng: platform function has no resolved firmware DMA view");
            Err(DriverError::Unsupported)
        }
    }
}

/// `dma_view` carries the resolved firmware DMA window for the function:
/// MMIO functions receive it from the transport capability (their own
/// descriptor holds no resources), PCI endpoints from their own descriptor.
#[cfg_attr(
    not(any(
        feature = "virtio-net",
        feature = "virtio-blk",
        feature = "virtio-9p",
        feature = "virtio-rng"
    )),
    expect(
        unused_variables,
        reason = "CG-024-lint-exceptions: dma_view is consumed by the net/blk/9p/rng dispatch \
                  arms; the hit exists only in configurations without any of them"
    )
)]
pub(super) fn dispatch_virtio_try_new<T: virtio::Transport + Send + 'static>(
    ctx: &kdevice::ProbeContext<'_>,
    kind: DeviceKind,
    transport: T,
    irq: Option<IrqResource>,
    dma_view: Option<DmaInfo>,
) -> DriverResult<VirtioBindingData> {
    match kind {
        #[cfg(feature = "virtio-net")]
        DeviceKind::Net => {
            use super::glue::VirtIoNet;
            kclass::publish_net(ctx, VirtIoNet::try_new(transport, irq, dma_view)?)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-blk")]
        DeviceKind::Block => {
            super::block::activate(ctx, transport, irq, dma_view).map(VirtioBindingData::Block)
        }
        #[cfg(feature = "virtio-gpu")]
        DeviceKind::Display => {
            super::gpu::activate(ctx, transport, irq, None)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-input")]
        DeviceKind::Input => {
            super::input::activate_mmio(ctx, transport, irq)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-socket")]
        DeviceKind::Vsock => {
            super::vsock::activate_mmio(ctx, transport, irq)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-9p")]
        DeviceKind::Fs9p => {
            use super::glue::VirtIo9p;
            kclass::publish_virtio_9p(ctx, VirtIo9p::try_new(transport, irq, dma_view)?)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-rng")]
        DeviceKind::Hwrng => {
            // A view that can drive the device-scoped backend selects it; any
            // other outcome — no view, or a view the backend rejects (a
            // non-coherent endpoint) — degrades to the legacy static HAL,
            // matching the net/blk/9p arms. `rng_dma_view` still refuses an
            // MMIO function with no resolved view, so that error propagates.
            let provider = crate::resource::resource_provider();
            let completion = crate::rng_completion::new_rng_completion();
            // `rng_dma_view` still refuses an MMIO function with no resolved
            // view; the classifier then refuses a non-identity window loudly
            // (unmodeled translation) and degrades only an identity view the
            // backend rejects (a non-coherent endpoint) to the counted
            // static-HAL arm.
            let backend = super::device_ops::dma_backend_or_degrade(rng_dma_view(
                &ctx.device().location(),
                dma_view,
            )?)?;
            // Each arm is its own monomorph (backends are distinct types);
            // both publish through the same dyn HwrngDeviceImpl.
            match backend {
                Some(backend) => {
                    let ops = <virtio::ops_shell::OpsShell<
                        _,
                        super::glue::VirtIoHalImpl,
                        virtio::DeviceDmaBackend,
                        { super::device_ops::RNG_QUEUE_DEPTH },
                    >>::new(transport, irq, backend, provider);
                    let device = virtio::VirtIoRngDev::try_new(ops, completion)?;
                    kclass::publish_hwrng(ctx, device)?;
                }
                None => {
                    super::device_ops::note_static_hal_fallback("rng");
                    let ops = <virtio::ops_shell::OpsShell<
                        _,
                        super::glue::VirtIoHalImpl,
                        virtio::StaticHal<super::glue::VirtIoHalImpl>,
                        { super::device_ops::RNG_QUEUE_DEPTH },
                    >>::new(
                        transport, irq, virtio::StaticHal::default(), provider
                    );
                    let device = virtio::VirtIoRngDev::try_new(ops, completion)?;
                    kclass::publish_hwrng(ctx, device)?;
                }
            }
            Ok(VirtioBindingData::NoPrivateState)
        }
        _ => Err(DriverError::Unsupported),
    }
}
