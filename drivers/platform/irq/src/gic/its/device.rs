// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! ITS devid/eventid ownership and coarse command-completion state.
//!
//! The teardown sequence is built here so [3] can execute it without
//! re-deriving the order; the property mask/clean step precedes this list.
//!
//! The allocator is the only component allowed to mint a hardware device ID or
//! event ID. Devid 0 is permanently reserved: QEMU's CPU-generated
//! `GITS_TRANSLATER` write uses requester ID 0, so the LPI end-to-end fixture
//! needs it as an explicit test key. The production allocator must never hand
//! it out, and a full-space scan test proves that property mechanically.

/// Maximum devid slots represented by the fixed allocator.
pub(super) const MAX_DEVICES: usize = 256;
/// Maximum event IDs per device; the B2c policy caps vectors at 16.
pub(super) const MAX_EVENTS_PER_DEVICE: usize = 64;
const DEVID_BITSET_WORDS: usize = MAX_DEVICES / 64;

/// Lifecycle state advanced only after the corresponding command completes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DeviceState {
    /// Devid/ITT reserved; MAPD has not completed.
    Reserved,
    /// MAPD and its SYNC completed.
    Bound,
    /// MAPTI and its SYNC completed for at least one event.
    Active,
    /// Device owner stopped; DISCARD/teardown is in progress.
    Quiescing,
}

#[derive(Clone, Copy)]
struct DeviceSlot {
    event_count: usize,
    state: DeviceState,
    used_events: u64,
}

/// Fixed-capacity ITS hardware-key allocator.
pub(super) struct DeviceAllocator {
    max_devices: usize,
    max_vectors: usize,
    devids: [u64; DEVID_BITSET_WORDS],
    slots: [Option<DeviceSlot>; MAX_DEVICES],
}

impl DeviceAllocator {
    /// Creates an allocator with devid 0 permanently reserved.
    pub(super) fn new(max_devices: usize, max_vectors: usize) -> Self {
        assert!(max_devices <= MAX_DEVICES);
        let mut devids = [0u64; DEVID_BITSET_WORDS];
        // Bit 0 is reserved for the explicit QEMU translater fixture. The
        // allocator scan starts at 1 and also asserts this invariant.
        devids[0] = 1;
        Self {
            max_devices,
            max_vectors: max_vectors.min(MAX_EVENTS_PER_DEVICE),
            devids,
            slots: [None; MAX_DEVICES],
        }
    }

    /// Allocates a nonzero devid with `event_count` event slots.
    pub(super) fn alloc_devid(&mut self, event_count: usize) -> Option<u32> {
        if event_count == 0 || event_count > self.max_vectors {
            return None;
        }
        for devid in 1..self.max_devices {
            let word = devid / 64;
            let bit = 1u64 << (devid % 64);
            if self.devids[word] & bit != 0 {
                continue;
            }
            assert!(devid != 0, "devid 0 must never be allocated");
            self.devids[word] |= bit;
            self.slots[devid] = Some(DeviceSlot {
                event_count,
                state: DeviceState::Reserved,
                used_events: 0,
            });
            return Some(devid as u32);
        }
        None
    }

    /// Marks a reserved device bound after MAPD+SYNC completes.
    pub(super) fn mark_bound(&mut self, devid: u32) -> bool {
        let Some(slot) = self.slot_mut(devid) else {
            return false;
        };
        if slot.state != DeviceState::Reserved {
            return false;
        }
        slot.state = DeviceState::Bound;
        true
    }

    /// Marks a bound device active after MAPTI+SYNC completes.
    pub(super) fn mark_active(&mut self, devid: u32) -> bool {
        let Some(slot) = self.slot_mut(devid) else {
            return false;
        };
        if slot.state != DeviceState::Bound {
            return false;
        }
        slot.state = DeviceState::Active;
        true
    }

    /// Starts teardown only after the device owner has stopped production.
    pub(super) fn mark_quiescing(&mut self, devid: u32) -> bool {
        let Some(slot) = self.slot_mut(devid) else {
            return false;
        };
        if !matches!(slot.state, DeviceState::Bound | DeviceState::Active) {
            return false;
        }
        slot.state = DeviceState::Quiescing;
        true
    }

    /// Claims one free event ID for a bound/active device.
    pub(super) fn alloc_event(&mut self, devid: u32) -> Option<u32> {
        let slot = self.slot_mut(devid)?;
        if !matches!(slot.state, DeviceState::Bound | DeviceState::Active) {
            return None;
        }
        for event in 0..slot.event_count {
            let bit = 1u64 << event;
            if slot.used_events & bit == 0 {
                slot.used_events |= bit;
                return Some(event as u32);
            }
        }
        None
    }

    /// Releases one event only after DISCARD+SYNC completed.
    pub(super) fn release_event(&mut self, devid: u32, event: u32) -> bool {
        let Some(slot) = self.slot_mut(devid) else {
            return false;
        };
        if slot.state != DeviceState::Quiescing {
            return false;
        }
        let Some(event) = usize::try_from(event).ok() else {
            return false;
        };
        if event >= slot.event_count || slot.used_events & (1u64 << event) == 0 {
            return false;
        }
        slot.used_events &= !(1u64 << event);
        true
    }

    /// Releases a devid only after every event has been released and the
    /// trailing MAPD-invalid SYNC has completed.
    pub(super) fn release_devid(&mut self, devid: u32) -> bool {
        let Some(slot) = self.slot_mut(devid) else {
            return false;
        };
        if slot.used_events != 0 || slot.state != DeviceState::Quiescing {
            return false;
        }
        self.slots[devid as usize] = None;
        let word = devid as usize / 64;
        let bit = 1u64 << (devid as usize % 64);
        self.devids[word] &= !bit;
        true
    }

    pub(super) fn state(&self, devid: u32) -> Option<DeviceState> {
        self.slot(devid).map(|slot| slot.state)
    }

    pub(super) fn has_events(&self, devid: u32) -> bool {
        self.slot(devid).is_some_and(|slot| slot.used_events != 0)
    }

    fn slot(&self, devid: u32) -> Option<&DeviceSlot> {
        let devid = usize::try_from(devid).ok()?;
        if devid == 0 || devid >= self.max_devices {
            return None;
        }
        self.slots[devid].as_ref()
    }

    fn slot_mut(&mut self, devid: u32) -> Option<&mut DeviceSlot> {
        let devid = usize::try_from(devid).ok()?;
        if devid == 0 || devid >= self.max_devices {
            return None;
        }
        self.slots[devid].as_mut()
    }
}

/// Teardown commands after the property byte has been disabled and cleaned.
///
/// Order is fixed: INV+SYNC, DISCARD+SYNC, MAPD(invalid)+SYNC. The caller
/// releases the event/devid only after the final SYNC completes. [3] executes
/// this sequence; [2] keeps it test-visible so the order cannot drift.
#[cfg(unittest)]
pub(super) fn teardown_sequence(
    devid: u32,
    event: u32,
    itt_phys: u64,
    sync_target: u64,
) -> [arm_gic_driver::v3::ItsCommand; 6] {
    use arm_gic_driver::v3::ItsCommand;
    [
        ItsCommand::inv(devid, event),
        ItsCommand::sync(sync_target),
        ItsCommand::discard(devid, event),
        ItsCommand::sync(sync_target),
        ItsCommand::mapd(devid, itt_phys, 0, false),
        ItsCommand::sync(sync_target),
    ]
}
