//! Host sleep accounting using the crosvm virtio-pvclock device.
//!
//! ARM retains the architectural timer as its clocksource. crosvm still
//! requires SET_PVCLOCK_PAGE before it starts reporting sleep intervals.
//!
//! The [crosvm device ABI] puts INJECT_SLEEP at feature bit 1 and the cumulative
//! sleep count at config offset 0 (LE64). The setup command has three LE64 fields,
//! a status byte at offset 24, and seven bytes of padding. The [queue handler]
//! writes the command back and reports the descriptor length, including padding.
//! The guest submits the full 32-byte command. The completion must cover the
//! status byte, but its seven trailing padding bytes carry no result.
//!
//! [crosvm device ABI]: https://chromium.googlesource.com/crosvm/crosvm/+/ad37df5a674fb504f3e55f27fba3ae7e1a0b1ddd/devices/src/virtio/pvclock.rs#194
//! [queue handler]: https://chromium.googlesource.com/crosvm/crosvm/+/ad37df5a674fb504f3e55f27fba3ae7e1a0b1ddd/devices/src/virtio/pvclock.rs#813

use crate::{
    Error, Result,
    hal::{BufferDirection, Dma, Hal},
    queue::SetupQueue,
    transport::{BoundedResetTransport, DeviceStatus, DeviceType, InterruptStatus, Transport},
};

const SET_PAGE_QUEUE: u16 = 0;
const CONFIG_READ_ATTEMPTS: usize = 10;
const REQUEST_SIZE: usize = 32;
const STATUS: usize = 24;

bitflags::bitflags! {
    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    struct Feature: u64 {
        const INJECT_SLEEP = 1 << 1;
        const VERSION_1 = 1 << 32;
        const ACCESS_PLATFORM = 1 << 33;
    }
}

fn read_total(transport: &impl Transport) -> Result<u64> {
    for _ in 0..CONFIG_READ_ATTEMPTS {
        let generation = transport.read_config_generation();
        let high = u32::from_le(transport.read_config_space(4)?);
        let low = u32::from_le(transport.read_config_space(0)?);
        // crosvm implementations can update the monotonic LE64 total without
        // changing the PCI config generation. A second high-word read detects
        // rollover between the two four-byte MMIO accesses in that case.
        if high == u32::from_le(transport.read_config_space(4)?)
            && transport.read_config_generation() == generation
        {
            return Ok((u64::from(high) << 32) | u64::from(low));
        }
    }
    Err(Error::NotReady)
}

/// Owns the setup queue and host-writable page until device reset.
pub struct VirtIOPvClock<H: Hal, T: BoundedResetTransport> {
    setup: SetupQueue<H, T, REQUEST_SIZE>,
    baseline_ns: u64,
}

impl<H: Hal, T: BoundedResetTransport> VirtIOPvClock<H, T> {
    /// Registers the page and establishes the device's initial sleep counter.
    /// `expired` must check a monotonic deadline in the caller's task context.
    pub fn new(transport: T, expired: impl Fn() -> bool) -> Result<Self> {
        if transport.device_type() != DeviceType::PvClock {
            return Err(Error::Unsupported);
        }
        let mut setup = SetupQueue::new(transport)?;
        let features = setup.negotiate(Feature::all())?;
        if !features.contains(Feature::VERSION_1 | Feature::INJECT_SLEEP)
            || !setup.transport().get_status().contains(DeviceStatus::FEATURES_OK)
        {
            return Err(Error::Unsupported);
        }

        // A notification can race registration/IRQ setup. Capture the baseline
        // before DRIVER_OK and compare with it after arming the IRQ.
        let baseline_ns = read_total(setup.transport())?;
        let translated = features.contains(Feature::ACCESS_PLATFORM);
        let page = Dma::new(1, BufferDirection::Both, translated)?;
        // SET_PVCLOCK_PAGE is one in/out descriptor. ARM supplies the page GPA
        // and leaves the two x86 time fields zero. The device overwrites status.
        let mut request = [0u8; REQUEST_SIZE];
        request[..8].copy_from_slice(&page.paddr().to_le_bytes());
        request[STATUS] = 0xff;
        setup.submit(SET_PAGE_QUEUE, translated, page, request, expired, |written| {
            match written.get(STATUS) {
                Some(0) => Ok(()),
                _ => Err(Error::IoError),
            }
        })?;
        Ok(Self { setup, baseline_ns })
    }

    /// Cumulative host sleep at the beginning of this registration epoch.
    pub fn baseline_ns(&self) -> u64 {
        self.baseline_ns
    }

    /// Acknowledges pending events on the shared PCI INTx line.
    pub fn ack_interrupt(&mut self) -> InterruptStatus {
        self.setup.ack_interrupt()
    }

    /// Reads cumulative host sleep in nanoseconds as one consistent sample.
    pub fn total_suspend_ns(&self) -> Result<u64> {
        read_total(self.setup.transport())
    }
}
