// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! VirtIO driver implementations for the descriptor-first driver core.
//!
//! Each VirtIO device type (net, blk, gpu, input, vsock, 9p) gets a
//! [`DeviceDriver`] impls that match the optional VirtIO type carried by the
//! PCI or platform identity produced during discovery.

use super::virtio_ids as ids;

mod glue;

#[cfg(feature = "virtio-gpu")]
mod gpu;

#[cfg(feature = "virtio-blk")]
mod block;

#[cfg(feature = "virtio-input")]
mod input;

use alloc::sync::Arc;

use driver_base::{DeviceKind, DriverError, DriverResult};
use driver_os_api::{DmaInfo, IrqResource, MmioClaim};
use kdevice::{
    BusTypeId, DeviceDesc, DeviceDriver, DeviceLocation, DeviceMatcher, DeviceObject,
    FirmwareMatchSpec, MatchResult, VirtioTypeMatcher,
};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use self::ids::{VIRTIO_MMIO_COMPATIBLE, virtio_type};
use crate::driver_registry::BoxedDriver;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Matcher chosen by the transport the driver is registered for.
///
/// PCI descriptors carry the VirtIO type discovered from config space, so the
/// PCI driver keeps [`VirtioTypeMatcher`]. Platform descriptors only carry the
/// `virtio,mmio` firmware identity; the concrete type is decided during probe.
enum VirtioMatcher {
    Pci(VirtioTypeMatcher),
    /// Platform transport owner: parentless virtio-mmio descriptor.
    MmioTransport(FirmwareMatchSpec),
    /// Platform function: child of a virtio-mmio transport descriptor. The
    /// parent guard is the whole point: a function driver must never claim the
    /// parentless transport descriptor, even when the transport probe fails.
    MmioFunction(FirmwareMatchSpec),
}

impl DeviceMatcher for VirtioMatcher {
    fn matches(&self, desc: &DeviceDesc) -> MatchResult {
        match self {
            Self::Pci(matcher) => matcher.matches(desc),
            Self::MmioTransport(matcher) => {
                if desc.parent().is_some() {
                    return MatchResult::NoMatch;
                }
                matcher.matches(desc)
            }
            Self::MmioFunction(matcher) => {
                if desc.parent().is_none() {
                    return MatchResult::NoMatch;
                }
                matcher.matches(desc)
            }
        }
    }

    fn firmware_spec(&self) -> Option<&FirmwareMatchSpec> {
        match self {
            Self::Pci(_) => None,
            Self::MmioTransport(spec) | Self::MmioFunction(spec) => Some(spec),
        }
    }
}

struct VirtioDriver {
    name: &'static str,
    kind: DeviceKind,
    device_type: u32,
    bus_type: BusTypeId,
    matcher: VirtioMatcher,
}

enum VirtioBindingData {
    #[cfg(any(
        feature = "virtio-net",
        feature = "virtio-socket",
        feature = "virtio-9p",
        feature = "virtio-rng",
        feature = "virtio-gpu",
        feature = "virtio-input",
    ))]
    NoPrivateState,
    #[cfg(feature = "virtio-blk")]
    Block(block::BlockActivation),
}

impl DeviceDriver for VirtioDriver {
    type Data = VirtioBindingData;

    fn name(&self) -> &'static str {
        self.name
    }

    fn device_kind(&self) -> DeviceKind {
        self.kind
    }

    fn bus_types(&self) -> &'static [BusTypeId] {
        if self.bus_type == BusTypeId::PCI {
            &[BusTypeId::PCI]
        } else {
            &[BusTypeId::PLATFORM]
        }
    }

    fn matcher(&self) -> &dyn DeviceMatcher {
        &self.matcher
    }

    fn probe_device(&self, ctx: &kdevice::ProbeContext<'_>) -> DriverResult<Self::Data> {
        activate_virtio_device(ctx, self.bus_type, self.kind, self.device_type)
    }

    fn supports_suspend(&self) -> bool {
        cfg!(feature = "virtio-blk") && self.kind == DeviceKind::Block
    }

    fn suspend(
        &self,
        _ctx: &kdevice::PmContext<'_>,
        data: Option<&mut Self::Data>,
    ) -> DriverResult<()> {
        #[cfg(feature = "virtio-blk")]
        if let Some(VirtioBindingData::Block(activation)) = data {
            return activation.device.suspend();
        }
        let _ = data;
        Err(driver_base::DriverError::Unsupported)
    }

    fn resume(
        &self,
        _ctx: &kdevice::PmContext<'_>,
        data: Option<&mut Self::Data>,
    ) -> DriverResult<()> {
        #[cfg(feature = "virtio-blk")]
        if let Some(VirtioBindingData::Block(activation)) = data {
            return activation.device.resume();
        }
        let _ = data;
        Err(driver_base::DriverError::Unsupported)
    }

    fn remove(
        &self,
        _ctx: &kdevice::RemoveContext<'_>,
        data: Option<&mut Self::Data>,
    ) -> DriverResult<()> {
        #[cfg(feature = "virtio-blk")]
        if let Some(VirtioBindingData::Block(activation)) = data {
            activation.close();
        }
        #[cfg(not(feature = "virtio-blk"))]
        let _ = data;
        Ok(())
    }
}

struct VirtioMmioTransportDriver {
    matcher: VirtioMatcher,
}

impl DeviceDriver for VirtioMmioTransportDriver {
    type Data = ();

    fn name(&self) -> &'static str {
        "virtio-mmio-transport"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Bus
    }

    fn bus_types(&self) -> &'static [BusTypeId] {
        &[BusTypeId::PLATFORM]
    }

    fn matcher(&self) -> &dyn DeviceMatcher {
        &self.matcher
    }

    fn probe_device(&self, ctx: &kdevice::ProbeContext<'_>) -> DriverResult<()> {
        let device = ctx.device();
        let Some(mmio) = device.first_mmio() else {
            return Err(DriverError::Unsupported);
        };
        let claim = crate::resource::claim_mmio_region(mmio, "virtio-mmio-transport")?;
        #[cfg(unittest)]
        if let Some(access) = virtio_mmio_support::fixture_for(mmio.base) {
            let mut access = access.with_claim(claim);
            let identification = access.identify(mmio.size)?;
            if identification.device_id == 0 {
                return Err(DriverError::Unsupported);
            }
            let transport = access.open(mmio.size)?;
            let capability = MmioCapability::new(
                MmioTransportCore::Fixture(transport),
                identification.device_id,
                device.first_irq(),
                device.dma(),
            );
            return insert_capability(device.id(), ctx.binding().clone(), Arc::new(capability));
        }
        let regs = crate::iomap_mmio(mmio.base, mmio.size, "virtio-mmio-transport")?;
        let mut access = MappedMmio {
            regs,
            mapping: MmioMapping::new(memaddr::VirtAddr::from_mut_ptr(regs.as_ptr()), claim),
        };
        let identification = access.identify(mmio.size)?;
        if identification.device_id == 0 {
            return Err(DriverError::Unsupported);
        }
        let transport = access.open(mmio.size)?;
        let capability = MmioCapability::new(
            MmioTransportCore::Real(transport),
            identification.device_id,
            device.first_irq(),
            device.dma(),
        );
        insert_capability(device.id(), ctx.binding().clone(), Arc::new(capability))
    }

    fn remove(
        &self,
        ctx: &kdevice::RemoveContext<'_>,
        _data: Option<&mut Self::Data>,
    ) -> DriverResult<()> {
        remove_capability(ctx.device().id(), ctx.binding());
        Ok(())
    }

    // The transport owner holds only the mapping and range claim; it drives no
    // device state of its own. Its function consumers suspend first (PM depth)
    // and quiesce the device through their own bindings, so a bound transport
    // must not veto system sleep. Keeping the mapping across S3 is the
    // firmware/function-domain contract; the full MMIO register-retention audit
    // across the VirtIO driver family is tracked for M5, not claimed here.
    fn supports_suspend(&self) -> bool {
        true
    }

    fn suspend(
        &self,
        _ctx: &kdevice::PmContext<'_>,
        _data: Option<&mut Self::Data>,
    ) -> DriverResult<()> {
        Ok(())
    }

    fn resume(
        &self,
        _ctx: &kdevice::PmContext<'_>,
        _data: Option<&mut Self::Data>,
    ) -> DriverResult<()> {
        Ok(())
    }
}

fn virtio_mmio_transport_descriptor() -> BoxedDriver {
    BoxedDriver::new(VirtioMmioTransportDriver {
        matcher: VirtioMatcher::MmioTransport(FirmwareMatchSpec {
            alias: "virtio-mmio-transport",
            dt_compatibles: &[VIRTIO_MMIO_COMPATIBLE],
            acpi_ids: &[],
        }),
    })
}

fn make_virtio_driver(
    name: &'static str,
    kind: DeviceKind,
    device_type: u32,
    bus_type: BusTypeId,
) -> BoxedDriver {
    let matcher = if bus_type == BusTypeId::PCI {
        VirtioMatcher::Pci(VirtioTypeMatcher { device_type })
    } else {
        VirtioMatcher::MmioFunction(FirmwareMatchSpec {
            // The alias is only consulted for platform-static devices; using
            // the driver name keeps this matcher from matching one by accident.
            alias: name,
            dt_compatibles: &[VIRTIO_MMIO_COMPATIBLE],
            acpi_ids: &[],
        })
    };
    BoxedDriver::new(VirtioDriver {
        name,
        kind,
        device_type,
        bus_type,
        matcher,
    })
}

macro_rules! virtio_driver_pair {
    (
        $pci_ctor:ident, $mmio_ctor:ident, $kind:expr, $vtype:expr, $pci_name:expr, $mmio_name:expr
    ) => {
        pub(crate) fn $pci_ctor() -> BoxedDriver {
            make_virtio_driver($pci_name, $kind, $vtype, BusTypeId::PCI)
        }

        pub(crate) fn $mmio_ctor() -> BoxedDriver {
            make_virtio_driver($mmio_name, $kind, $vtype, BusTypeId::PLATFORM)
        }
    };
}

// ---------------------------------------------------------------------------
// Shared activate logic
// ---------------------------------------------------------------------------

/// Activate a VirtIO device using the path selected by its bus.
///
/// The PCI path already knows the VirtIO type from config space; the platform
/// path must identify the device from its read-only MMIO header before it can
/// decide.
#[expect(
    clippy::allow_attributes,
    reason = "CG-024-lint-exceptions: Device activation inputs are used only by enabled VirtIO \
              device features"
)]
#[allow(
    unused_variables,
    reason = "CG-024-lint-exceptions: unused_variables: Device activation inputs are used only by \
              enabled VirtIO device features"
)]
fn activate_virtio_device(
    ctx: &kdevice::ProbeContext<'_>,
    bus_type: BusTypeId,
    device_kind: DeviceKind,
    vtype: u32,
) -> DriverResult<VirtioBindingData> {
    if bus_type == BusTypeId::PCI {
        activate_virtio_pci(ctx, device_kind)
    } else if bus_type == BusTypeId::PLATFORM {
        activate_virtio_mmio(ctx, device_kind, vtype)
    } else {
        log::warn!(
            "virtio {device_kind:?} at {:?}: unsupported bus type {}",
            ctx.device().location(),
            bus_type.name()
        );
        Err(DriverError::Unsupported)
    }
}

// ---------------------------------------------------------------------------
// PCI transport activate + dispatch
// ---------------------------------------------------------------------------

fn activate_virtio_pci(
    ctx: &kdevice::ProbeContext<'_>,
    device_kind: DeviceKind,
) -> DriverResult<VirtioBindingData> {
    use pci::{DeviceFunction, PciBus};

    let device = ctx.device();
    let (segment, bus_nr, dev_nr, function) = match device.location() {
        DeviceLocation::Pci {
            segment,
            bus,
            device,
            function,
        } => (segment, bus, device, function),
        _ => return Err(DriverError::InvalidInput),
    };

    let _ = segment; // segment 0 only for now

    // ECAM access is a real dependency on the PCI host bridge: the endpoint
    // must not probe while the bridge is exiting and must be unbound first if
    // the bridge is removed.
    if let Some(bridge) = ctx.parent_supplier() {
        match ctx.add_dependency(bridge)? {
            kdevice::DependencyResult::Ready => {}
            kdevice::DependencyResult::Waiting => return Err(DriverError::Deferred),
        }
    }

    // Re-open the bus to get a `PciRoot` for `probe_pci_device`. The ECAM
    // mapping is idempotent (`memspace::iomap_device` returns the cached
    // mapping) and `configure_pci_device_if_needed` is a no-op because BAR
    // configuration was already performed during PCI bus discovery.
    let mut pci_bus = PciBus::new(crate::bus::pci_support::pci_cam_kind()).map_err(|err| {
        log::warn!("virtio PCI activate: PciBus::new failed: {:?}", err);
        DriverError::Io
    })?;
    let bdf = DeviceFunction {
        bus: bus_nr,
        device: dev_nr,
        function,
    };

    let (root, config) = pci_bus.parts_mut();
    crate::bus::pci_support::configure_pci_device_if_needed(root, bdf)?;
    let dev_info = root
        .enumerate_bus(bus_nr)
        .find(|(b, _)| *b == bdf)
        .map(|(_, info)| info)
        .ok_or(DriverError::BadState)?;

    let intx = device.first_irq();

    let probed = virtio::probe_pci_device::<glue::VirtIoHalImpl, pci::MmioCam<'static>>(
        root,
        bdf,
        &dev_info,
        config,
        intx,
        crate::resource::resource_provider(),
    );

    // Only an explicit "no interrupt" probe result is related to this
    // device's INTx discovery status. A transport failure stays a transport
    // failure even when the device also has no routed interrupt.
    let (ty, transport, irq) = match probed {
        Ok(probed) => probed,
        Err(virtio::PciProbeError::NotVirtio) => return Err(DriverError::Unsupported),
        Err(virtio::PciProbeError::Transport) => return Err(DriverError::Io),
        Err(virtio::PciProbeError::NoInterrupt) => {
            return Err(no_interrupt_error(device.as_ref(), device_kind));
        }
    };

    if ty != device_kind {
        return Err(DriverError::Unsupported);
    }

    #[cfg(feature = "virtio-gpu")]
    if device_kind == DeviceKind::Display {
        return gpu::activate(ctx, transport, Some(irq), Some((config, bdf)))
            .map(|_| VirtioBindingData::NoPrivateState);
    }
    #[cfg(feature = "virtio-input")]
    if device_kind == DeviceKind::Input {
        return input::activate_pci(ctx, transport, irq, config, bdf)
            .map(|_| VirtioBindingData::NoPrivateState);
    }

    #[cfg(feature = "virtio-net")]
    if device_kind == DeviceKind::Net {
        let config_irq = transport.config_irq();
        kclass::publish_net(
            ctx,
            glue::VirtIoNet::try_new_with_config_irq(transport, Some(irq), config_irq)?,
        )?;
        return Ok(VirtioBindingData::NoPrivateState);
    }

    dispatch_virtio_try_new(ctx, device_kind, transport, Some(irq), ctx.device().dma())
}

/// Arm this function after its handler is live. LIFO cleanup masks just the
/// function before its shared IRQ action is removed.
#[cfg(any(feature = "virtio-gpu", feature = "virtio-input"))]
fn arm_pci_intx(
    ctx: &kdevice::ProbeContext<'_>,
    config: &mut pci::PciConfigAccess,
    bdf: pci::DeviceFunction,
) -> DriverResult<()> {
    let mut cleanup_config = *config;
    ctx.add_cleanup(move || set_pci_intx_disabled(&mut cleanup_config, bdf, true))?;
    set_pci_intx_disabled(config, bdf, false);
    Ok(())
}

/// Converts an explicit `NoInterrupt` probe result into an activation error.
///
/// The discovery status stored on the device is driver-neutral; this policy
/// layer is the only place that relates it to the activation failure. The
/// detailed firmware error was logged by the PCI INTx resolver.
fn no_interrupt_error(device: &DeviceObject, device_kind: DeviceKind) -> DriverError {
    #[cfg(target_arch = "x86_64")]
    {
        match device.intx_route() {
            Some(kdevice::IntxRouteStatus::NotConnected) => {
                log::warn!(
                    "virtio {device_kind:?} at {:?}: no interrupt and firmware reports no INTx \
                     connection",
                    device.location()
                );
                DriverError::Unsupported
            }
            Some(kdevice::IntxRouteStatus::Failed) => {
                log::error!(
                    "virtio {device_kind:?} at {:?}: no interrupt and INTx route resolution failed",
                    device.location()
                );
                DriverError::Io
            }
            Some(kdevice::IntxRouteStatus::Routed) => {
                log::error!(
                    "virtio {device_kind:?} at {:?}: no interrupt despite a routed INTx resource",
                    device.location()
                );
                DriverError::Io
            }
            None => {
                log::warn!(
                    "virtio {device_kind:?} at {:?}: no interrupt and no INTx discovery result",
                    device.location()
                );
                DriverError::Io
            }
        }
    }

    #[cfg(not(target_arch = "x86_64"))]
    {
        log::warn!(
            "virtio {device_kind:?} at {:?}: no interrupt available",
            device.location()
        );
        DriverError::BadState
    }
}

/// Converts a read-only identification error into a driver error.
fn mmio_error(error: virtio::MmioError) -> DriverError {
    match error {
        virtio::MmioError::MmioRegionTooSmall | virtio::MmioError::Misaligned => {
            DriverError::InvalidInput
        }
        _ => DriverError::Io,
    }
}

/// One reference to an MMIO mapping obtained from [`crate::iomap_mmio`],
/// together with the exclusive claim on the mapped physical range.
///
/// [`crate::iomap_mmio`] takes a reference on every call, including cached
/// hits, so the probe owns exactly this reference. The successful transport
/// owns this guard, which makes the release happen after the transport's last
/// register access and its `Drop` reset; failed probes drop it on return.
/// The claim is released after `iounmap` because fields drop in declaration
/// order after this type's `Drop` body.
struct MmioMapping {
    vaddr: memaddr::VirtAddr,
    _claim: MmioClaim,
}

impl MmioMapping {
    fn new(vaddr: memaddr::VirtAddr, claim: MmioClaim) -> Self {
        Self {
            vaddr,
            _claim: claim,
        }
    }
}

impl Drop for MmioMapping {
    fn drop(&mut self) {
        let _ = memspace::iounmap(self.vaddr);
    }
}

#[cfg(feature = "virtio")]
enum MmioTransportCore {
    Real(virtio::OwnedMmioTransport<MmioMapping>),
    #[cfg(unittest)]
    Fixture(virtio_mmio_support::FixtureTransport),
}

#[cfg(feature = "virtio")]
impl virtio::Transport for MmioTransportCore {
    fn device_type(&self) -> virtio::DeviceType {
        match self {
            Self::Real(t) => t.device_type(),
            #[cfg(unittest)]
            Self::Fixture(t) => t.device_type(),
        }
    }

    fn read_device_features(&mut self) -> u64 {
        match self {
            Self::Real(t) => t.read_device_features(),
            #[cfg(unittest)]
            Self::Fixture(t) => t.read_device_features(),
        }
    }

    fn write_driver_features(&mut self, f: u64) {
        match self {
            Self::Real(t) => t.write_driver_features(f),
            #[cfg(unittest)]
            Self::Fixture(t) => t.write_driver_features(f),
        }
    }

    fn max_queue_size(&mut self, q: u16) -> u32 {
        match self {
            Self::Real(t) => t.max_queue_size(q),
            #[cfg(unittest)]
            Self::Fixture(t) => t.max_queue_size(q),
        }
    }

    fn notify(&mut self, q: u16) {
        match self {
            Self::Real(t) => t.notify(q),
            #[cfg(unittest)]
            Self::Fixture(t) => t.notify(q),
        }
    }

    fn get_status(&self) -> virtio::DeviceStatus {
        match self {
            Self::Real(t) => t.get_status(),
            #[cfg(unittest)]
            Self::Fixture(t) => t.get_status(),
        }
    }

    fn set_status(&mut self, s: virtio::DeviceStatus) {
        match self {
            Self::Real(t) => t.set_status(s),
            #[cfg(unittest)]
            Self::Fixture(t) => t.set_status(s),
        }
    }

    fn set_guest_page_size(&mut self, s: u32) {
        match self {
            Self::Real(t) => t.set_guest_page_size(s),
            #[cfg(unittest)]
            Self::Fixture(t) => t.set_guest_page_size(s),
        }
    }

    fn requires_legacy_layout(&self) -> bool {
        match self {
            Self::Real(t) => t.requires_legacy_layout(),
            #[cfg(unittest)]
            Self::Fixture(t) => t.requires_legacy_layout(),
        }
    }

    fn queue_set(
        &mut self,
        q: u16,
        size_elements: u32,
        d: virtio::PhysAddr,
        dr: virtio::PhysAddr,
        de: virtio::PhysAddr,
    ) {
        match self {
            Self::Real(t) => t.queue_set(q, size_elements, d, dr, de),
            #[cfg(unittest)]
            Self::Fixture(t) => t.queue_set(q, size_elements, d, dr, de),
        }
    }

    fn queue_unset(&mut self, q: u16) {
        match self {
            Self::Real(t) => t.queue_unset(q),
            #[cfg(unittest)]
            Self::Fixture(t) => t.queue_unset(q),
        }
    }

    fn queue_used(&mut self, q: u16) -> bool {
        match self {
            Self::Real(t) => t.queue_used(q),
            #[cfg(unittest)]
            Self::Fixture(t) => t.queue_used(q),
        }
    }

    /// Acknowledges pending interrupts. Reachable from IRQ context through a
    /// function lease: a single register access, never sleeps, never
    /// allocates, holds no locks above the `SpinNoIrq` core.
    fn ack_interrupt(&mut self) -> virtio::InterruptStatus {
        match self {
            Self::Real(t) => t.ack_interrupt(),
            #[cfg(unittest)]
            Self::Fixture(t) => t.ack_interrupt(),
        }
    }

    fn read_config_generation(&self) -> u32 {
        match self {
            Self::Real(t) => t.read_config_generation(),
            #[cfg(unittest)]
            Self::Fixture(t) => t.read_config_generation(),
        }
    }

    fn read_config_space<U: FromBytes + IntoBytes>(
        &self,
        offset_bytes: usize,
    ) -> virtio::VirtioResult<U> {
        match self {
            Self::Real(t) => t.read_config_space(offset_bytes),
            #[cfg(unittest)]
            Self::Fixture(t) => t.read_config_space(offset_bytes),
        }
    }

    fn write_config_space<U: IntoBytes + Immutable>(
        &mut self,
        offset_bytes: usize,
        value: U,
    ) -> virtio::VirtioResult<()> {
        match self {
            Self::Real(t) => t.write_config_space(offset_bytes, value),
            #[cfg(unittest)]
            Self::Fixture(t) => t.write_config_space(offset_bytes, value),
        }
    }
}

/// Shared register core retained by the transport binding.
pub(crate) struct MmioCapability<T: virtio::Transport> {
    core: Arc<kspin::SpinNoIrq<T>>,
    device_type: u32,
    irq: Option<IrqResource>,
    /// Firmware DMA view fixed at transport discovery (design §3): functions
    /// allocate their own queues against this view; the transport never owns
    /// DMA buffers itself.
    dma: Option<DmaInfo>,
}

impl<T: virtio::Transport + Send + 'static> MmioCapability<T> {
    pub(crate) fn new(
        core: T,
        device_type: u32,
        irq: Option<IrqResource>,
        dma: Option<DmaInfo>,
    ) -> Self {
        Self {
            core: Arc::new(kspin::SpinNoIrq::new(core)),
            device_type,
            irq,
            dma,
        }
    }

    /// Firmware DMA view carried by the transport descriptor.
    pub(crate) fn dma_view(&self) -> Option<DmaInfo> {
        self.dma
    }

    pub(crate) fn device_type(&self) -> u32 {
        self.device_type
    }

    pub(crate) fn irq(&self) -> Option<IrqResource> {
        self.irq
    }

    pub(crate) fn lease(&self) -> TransportLease<T> {
        TransportLease {
            core: self.core.clone(),
        }
    }
}

#[cfg(feature = "virtio")]
pub(crate) const MAX_MMIO_TRANSPORTS: usize = 64;

#[cfg(feature = "virtio")]
struct CapabilitySlot {
    device: kdevice::DeviceId,
    binding: kdevice::BindingRef,
    capability: Arc<MmioCapability<MmioTransportCore>>,
}

#[cfg(feature = "virtio")]
kspin::static_lock! {
    static MMIO_CAPABILITIES: kspin::SpinNoPreempt<[Option<CapabilitySlot>; MAX_MMIO_TRANSPORTS]> =
        kspin::SpinNoPreempt::new([const { None }; MAX_MMIO_TRANSPORTS]);
}

#[cfg(feature = "virtio")]
fn insert_capability(
    device: kdevice::DeviceId,
    binding: kdevice::BindingRef,
    capability: Arc<MmioCapability<MmioTransportCore>>,
) -> DriverResult<()> {
    let mut table = MMIO_CAPABILITIES.lock();
    if table
        .iter()
        .flatten()
        .any(|slot| slot.device == device && slot.binding.same_instance(&binding))
    {
        return Err(DriverError::BadState);
    }
    let Some(slot) = table.iter_mut().find(|slot| slot.is_none()) else {
        return Err(DriverError::NoMemory);
    };
    *slot = Some(CapabilitySlot {
        device,
        binding,
        capability,
    });
    Ok(())
}

#[cfg(feature = "virtio")]
fn remove_capability(device: kdevice::DeviceId, binding: &kdevice::BindingRef) {
    let removed = {
        let mut table = MMIO_CAPABILITIES.lock();
        let mut removed = None;
        for slot in table.iter_mut() {
            if slot.as_ref().is_some_and(|current| {
                current.device == device && current.binding.same_instance(binding)
            }) {
                removed = slot.take();
                break;
            }
        }
        removed
    };
    drop(removed);
}

#[cfg(feature = "virtio")]
fn capability_for_supplier(
    supplier: &kdevice::SupplierRef,
) -> Option<Arc<MmioCapability<MmioTransportCore>>> {
    let binding = supplier.binding_ref()?;
    let table = MMIO_CAPABILITIES.lock();
    table.iter().flatten().find_map(|slot| {
        (slot.device == supplier.device_id() && slot.binding.same_instance(&binding))
            .then(|| slot.capability.clone())
    })
}

#[cfg(unittest)]
pub(crate) fn reset_capabilities_for_tests() {
    // Detach under the lock, drop outside it: the last `Arc` reference
    // releases the transport mapping and its range claim, which must not run
    // inside the capability-table spinlock.
    let mut old = [const { None }; MAX_MMIO_TRANSPORTS];
    {
        let mut table = MMIO_CAPABILITIES.lock();
        core::mem::swap(&mut *table, &mut old);
    }
    drop(old);
}

/// Function-side handle over a capability owned by the transport binding.
///
/// # Execution context
///
/// Every method is reachable from IRQ context (queue interrupt handlers own a
/// lease, and `ack_interrupt` by definition runs in a handler). All access is
/// a single register read or write serialized on the `SpinNoIrq` core, so it
/// never sleeps, never allocates, and is safe to call from task or interrupt
/// context with interrupts disabled. Callers must not hold the device
/// descriptor lock, the capability table, or any registry lock while calling
/// (lock order §6: `D(function) -> Cap -> Irq core` only).
pub(crate) struct TransportLease<T: virtio::Transport> {
    core: Arc<kspin::SpinNoIrq<T>>,
}

impl<T: virtio::Transport> virtio::Transport for TransportLease<T> {
    fn device_type(&self) -> virtio::DeviceType {
        self.core.lock().device_type()
    }

    fn read_device_features(&mut self) -> u64 {
        self.core.lock().read_device_features()
    }

    fn write_driver_features(&mut self, driver_features: u64) {
        self.core.lock().write_driver_features(driver_features);
    }

    fn max_queue_size(&mut self, queue: u16) -> u32 {
        self.core.lock().max_queue_size(queue)
    }

    fn notify(&mut self, queue: u16) {
        self.core.lock().notify(queue);
    }

    fn get_status(&self) -> virtio::DeviceStatus {
        self.core.lock().get_status()
    }

    fn set_status(&mut self, status: virtio::DeviceStatus) {
        self.core.lock().set_status(status);
    }

    fn set_guest_page_size(&mut self, guest_page_size: u32) {
        self.core.lock().set_guest_page_size(guest_page_size);
    }

    fn requires_legacy_layout(&self) -> bool {
        self.core.lock().requires_legacy_layout()
    }

    fn queue_set(
        &mut self,
        queue: u16,
        size_elements: u32,
        descriptors: virtio::PhysAddr,
        driver_area: virtio::PhysAddr,
        device_area: virtio::PhysAddr,
    ) {
        self.core
            .lock()
            .queue_set(queue, size_elements, descriptors, driver_area, device_area);
    }

    fn queue_unset(&mut self, queue: u16) {
        self.core.lock().queue_unset(queue);
    }

    fn queue_used(&mut self, queue: u16) -> bool {
        self.core.lock().queue_used(queue)
    }

    /// See [`TransportLease`] execution-context contract: IRQ-reachable,
    /// single register access under the `SpinNoIrq` core, no sleeping.
    fn ack_interrupt(&mut self) -> virtio::InterruptStatus {
        self.core.lock().ack_interrupt()
    }

    fn read_config_generation(&self) -> u32 {
        self.core.lock().read_config_generation()
    }

    fn read_config_space<U: FromBytes + IntoBytes>(
        &self,
        offset_bytes: usize,
    ) -> virtio::VirtioResult<U> {
        self.core.lock().read_config_space(offset_bytes)
    }

    fn write_config_space<U: IntoBytes + Immutable>(
        &mut self,
        offset_bytes: usize,
        value: U,
    ) -> virtio::VirtioResult<()> {
        self.core.lock().write_config_space(offset_bytes, value)
    }
}

/// Probe-time access to a VirtIO MMIO region.
///
/// The production implementation maps a physical region and holds the shared
/// [`MmioClaim`] on its range; unit tests substitute a fixture so the real
/// candidate chain, claim ordering and decision order can be exercised without
/// hardware.
trait MmioAccess {
    /// Transport opened by [`MmioAccess::open`].
    type Transport: virtio::Transport + Send + 'static;

    /// Identifies the device from read-only header fields.
    fn identify(&mut self, size: usize) -> Result<virtio::MmioIdentification, DriverError>;

    /// Opens the transport. Must only be called after identification matched.
    fn open(self, size: usize) -> DriverResult<Self::Transport>;
}

/// A mapped MMIO region plus the reference that keeps it mapped.
struct MappedMmio {
    regs: core::ptr::NonNull<u8>,
    mapping: MmioMapping,
}

impl MmioAccess for MappedMmio {
    type Transport = virtio::OwnedMmioTransport<MmioMapping>;

    fn identify(&mut self, size: usize) -> Result<virtio::MmioIdentification, DriverError> {
        // SAFETY: `regs` is the valid, aligned mapping described by
        // `mmio.size`. `mapping` holds the shared exclusive claim on this
        // physical range from before this call. Every participant of the
        // `driver_os_api::MmioClaimOp` contract is refused overlapping claims,
        // including a duplicate descriptor that `DeviceManager::rescan` may
        // register while a live transport still owns the range. Discovery no
        // longer maps or reads VirtIO MMIO registers, and no transport or
        // interrupt handler exists for this descriptor before this call, so no
        // other participant can alias the region while the read-only
        // `UniqueMmioPointer` exists.
        unsafe { virtio::identify_mmio_device(self.regs, size) }.map_err(|error| {
            log::warn!("read-only MMIO identification failed: {error:?}");
            mmio_error(error)
        })
    }

    fn open(self, size: usize) -> DriverResult<Self::Transport> {
        // SAFETY: Same mapping and exclusive-claim argument as `identify`; the
        // header matched this driver, so this is the device it describes. The
        // returned transport owns `mapping`, so both the mapping and its claim
        // outlive the transport's last access and `Drop`.
        let transport =
            unsafe { virtio::open_mmio_transport(self.regs, size) }.map_err(|error| {
                log::warn!("failed to open MMIO transport: {error:?}");
                mmio_error(error)
            })?;
        Ok(virtio::OwnedMmioTransport::new(transport, self.mapping))
    }
}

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
fn activate_virtio_mmio(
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
/// arrives through the transport capability. A PCI endpoint keeps its own
/// descriptor view and the plain constructor (`Ok(None)`). An MMIO function
/// without a resolved view is refused — the round-2 regression read the
/// resource-less function descriptor here and silently returned
/// `Unsupported` for every MMIO RNG. This helper is the only consumer of the
/// dispatch's `dma_view` parameter; bypassing it makes the helper dead code,
/// which the denied `dead_code` lint turns into a build failure.
#[cfg(feature = "virtio-rng")]
fn rng_dma_view(
    location: &DeviceLocation,
    dma_view: Option<DmaInfo>,
) -> Result<Option<DmaInfo>, DriverError> {
    match (location, dma_view) {
        (DeviceLocation::Pci { .. }, _) => Ok(None),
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
    not(feature = "virtio-rng"),
    expect(
        unused_variables,
        reason = "CG-024-lint-exceptions: dma_view is consumed only by the virtio-rng dispatch \
                  arm; the hit exists exactly in configurations without that feature"
    )
)]
fn dispatch_virtio_try_new<T: virtio::Transport + Send + 'static>(
    ctx: &kdevice::ProbeContext<'_>,
    kind: DeviceKind,
    transport: T,
    irq: Option<IrqResource>,
    dma_view: Option<DmaInfo>,
) -> DriverResult<VirtioBindingData> {
    match kind {
        #[cfg(feature = "virtio-net")]
        DeviceKind::Net => {
            use glue::VirtIoNet;
            kclass::publish_net(ctx, VirtIoNet::try_new(transport, irq)?)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-blk")]
        DeviceKind::Block => block::activate(ctx, transport, irq).map(VirtioBindingData::Block),
        #[cfg(feature = "virtio-gpu")]
        DeviceKind::Display => {
            gpu::activate(ctx, transport, irq, None)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-input")]
        DeviceKind::Input => {
            input::activate_mmio(ctx, transport, irq)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-socket")]
        DeviceKind::Vsock => {
            use glue::VirtIoSocket;
            // Unit-test scenarios always run the counting HAL wrapper so the
            // claim/DMA scenarios can attribute buffer traffic; counting is a
            // transparent superset of the production HAL.
            #[cfg(unittest)]
            kclass::publish_vsock(ctx, VirtIoSocket::try_new_counting(transport, irq)?)?;
            #[cfg(not(unittest))]
            kclass::publish_vsock(ctx, VirtIoSocket::try_new(transport, irq)?)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-9p")]
        DeviceKind::Fs9p => {
            use glue::VirtIo9p;
            kclass::publish_virtio_9p(ctx, VirtIo9p::try_new(transport, irq)?)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        #[cfg(feature = "virtio-rng")]
        DeviceKind::Hwrng => {
            use glue::VirtIoRng;

            let device = match rng_dma_view(&ctx.device().location(), dma_view)? {
                Some(info) => VirtIoRng::try_new_with_dma(transport, irq, info)?,
                None => VirtIoRng::try_new(transport, irq)?,
            };
            kclass::publish_hwrng(ctx, device)?;
            Ok(VirtioBindingData::NoPrivateState)
        }
        _ => Err(DriverError::Unsupported),
    }
}

// ---------------------------------------------------------------------------
// Concrete drivers for each VirtIO device type
// ---------------------------------------------------------------------------

#[cfg(feature = "virtio-net")]
virtio_driver_pair!(
    virtio_net_pci_descriptor,
    virtio_net_mmio_descriptor,
    DeviceKind::Net,
    virtio_type::NET,
    "virtio-net-pci",
    "virtio-net-mmio"
);

#[cfg(feature = "virtio-blk")]
virtio_driver_pair!(
    virtio_blk_pci_descriptor,
    virtio_blk_mmio_descriptor,
    DeviceKind::Block,
    virtio_type::BLOCK,
    "virtio-blk-pci",
    "virtio-blk-mmio"
);

#[cfg(feature = "virtio-gpu")]
virtio_driver_pair!(
    virtio_gpu_pci_descriptor,
    virtio_gpu_mmio_descriptor,
    DeviceKind::Display,
    virtio_type::GPU,
    "virtio-gpu-pci",
    "virtio-gpu-mmio"
);

#[cfg(feature = "virtio-input")]
virtio_driver_pair!(
    virtio_input_pci_descriptor,
    virtio_input_mmio_descriptor,
    DeviceKind::Input,
    virtio_type::INPUT,
    "virtio-input-pci",
    "virtio-input-mmio"
);

#[cfg(feature = "virtio-socket")]
virtio_driver_pair!(
    virtio_vsock_pci_descriptor,
    virtio_vsock_mmio_descriptor,
    DeviceKind::Vsock,
    virtio_type::VSOCK,
    "virtio-vsock-pci",
    "virtio-vsock-mmio"
);

#[cfg(feature = "virtio-9p")]
virtio_driver_pair!(
    virtio_9p_pci_descriptor,
    virtio_9p_mmio_descriptor,
    DeviceKind::Fs9p,
    virtio_type::NINEP,
    "virtio-9p-pci",
    "virtio-9p-mmio"
);

#[cfg(feature = "virtio-rng")]
virtio_driver_pair!(
    virtio_rng_pci_descriptor,
    virtio_rng_mmio_descriptor,
    DeviceKind::Hwrng,
    virtio_type::RNG,
    "virtio-rng-pci",
    "virtio-rng-mmio"
);

const DRIVER_FACTORIES: &[crate::driver_registry::DriverFactory] = &[
    virtio_mmio_transport_descriptor,
    #[cfg(feature = "virtio-net")]
    virtio_net_pci_descriptor,
    #[cfg(feature = "virtio-net")]
    virtio_net_mmio_descriptor,
    #[cfg(feature = "virtio-blk")]
    virtio_blk_pci_descriptor,
    #[cfg(feature = "virtio-blk")]
    virtio_blk_mmio_descriptor,
    #[cfg(feature = "virtio-gpu")]
    virtio_gpu_pci_descriptor,
    #[cfg(feature = "virtio-gpu")]
    virtio_gpu_mmio_descriptor,
    #[cfg(feature = "virtio-input")]
    virtio_input_pci_descriptor,
    #[cfg(feature = "virtio-input")]
    virtio_input_mmio_descriptor,
    #[cfg(feature = "virtio-socket")]
    virtio_vsock_pci_descriptor,
    #[cfg(feature = "virtio-socket")]
    virtio_vsock_mmio_descriptor,
    #[cfg(feature = "virtio-9p")]
    virtio_9p_pci_descriptor,
    #[cfg(feature = "virtio-9p")]
    virtio_9p_mmio_descriptor,
    #[cfg(feature = "virtio-rng")]
    virtio_rng_pci_descriptor,
    #[cfg(feature = "virtio-rng")]
    virtio_rng_mmio_descriptor,
];

/// Register all enabled VirtIO drivers with the given registrar.
pub(crate) fn register_all(registrar: &mut crate::driver_registry::DriverRegistrar) {
    crate::driver_registry::register_factories(registrar, DRIVER_FACTORIES);
}

/// Masks or unmasks legacy INTx delivery for one PCI function.
///
/// A transport that has reached `DRIVER_OK` may assert its level-triggered
/// line at any time. Activation that installs the interrupt owner later masks
/// INTx first and unmasks it only once the action is registered, so a shared
/// line never sees an unrouted assertion.
///
/// Every caller belongs to a device kind that installs its interrupt owner
/// late, so a configuration that enables `virtio` but none of those kinds —
/// virtcca enables virtio without display or input — has no user of this.
///
/// Only the device kinds that mask INTx at probe and unmask it after
/// registering their handler call this. A configuration with `virtio` but
/// neither kind (virtcca enables virtio without display or input) has no
/// caller, so the definition is expected to be dead there. `unittest` alone is
/// not a caller either: the input test module that names it is gated on
/// `virtio-input` as well.
#[cfg_attr(
    not(any(feature = "virtio-gpu", feature = "virtio-input")),
    expect(
        dead_code,
        reason = "CG-024-lint-exceptions: dead_code: probe-time INTx masking is shared by every \
                  device kind that installs its interrupt owner late; a virtio configuration may \
                  enable neither virtio-gpu nor virtio-input (virtcca does), leaving the helper \
                  unused. It is used as soon as either kind is enabled, which is every \
                  configuration that has a display or input device"
    )
)]
pub(super) fn set_pci_intx_disabled(
    config: &mut pci::PciConfigAccess,
    bdf: pci::DeviceFunction,
    is_disabled: bool,
) {
    const INTERRUPT_DISABLE: u16 = 1 << 10;
    const STATUS_COMMAND_OFFSET: u16 = 0x04;

    let status_command = config.read_word(bdf, STATUS_COMMAND_OFFSET);
    let command = if is_disabled {
        status_command as u16 | INTERRUPT_DISABLE
    } else {
        status_command as u16 & !INTERRUPT_DISABLE
    };
    // Status has write-one-to-clear bits in the same 32-bit word. Only write
    // the Command halfword so a pending Status bit is not cleared here.
    config.write_halfword(bdf, STATUS_COMMAND_OFFSET, command);
}

#[cfg(unittest)]
unittest::path_mod_test!(
    virtio_mmio_support,
    "../../../ut-tests/virtio_mmio_support.rs"
);

#[cfg(all(feature = "virtio-socket", unittest))]
unittest::path_mod_test!(
    virtio_mmio_claim_unittest,
    "../../../ut-tests/virtio_mmio_claim.rs"
);

unittest::path_mod_test!(
    virtio_mmio_match_unittest,
    "../../../ut-tests/virtio_mmio_match.rs"
);
