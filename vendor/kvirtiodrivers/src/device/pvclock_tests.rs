//! Exercise the single SET_PVCLOCK_PAGE command and config IRQ independently
//! of a hypervisor, using the same bounce-buffer HAL as other virtio tests.

use std::sync::{Arc, Mutex, atomic::Ordering};

use crate::{
    Error,
    device::pvclock::VirtIOPvClock,
    hal::fake::FakeHal,
    transport::{
        DeviceStatus, DeviceType, InterruptStatus,
        fake::{FakeTransport, State},
    },
};

type Backend = State<[u32; 4]>;
const INJECT_SLEEP: u64 = 1 << 1;
const VERSION_1: u64 = 1 << 32;
const ACCESS_PLATFORM: u64 = 1 << 33;

fn transport(features: u64) -> (FakeTransport<[u32; 4]>, Arc<Mutex<Backend>>) {
    let state = Arc::new(Mutex::new(Backend::new(vec![Default::default()], [0; 4])));
    let transport = FakeTransport {
        device_type: DeviceType::PvClock,
        max_queue_size: 1,
        device_features: features,
        state: state.clone(),
    };
    (transport, state)
}

#[test]
fn registration_and_changed_cumulative_config_are_visible() {
    let (transport, state) = transport(VERSION_1 | INJECT_SLEEP | ACCESS_PLATFORM);
    state.lock().unwrap().config_space[0] = 1_000;
    let mut device = VirtIOPvClock::<FakeHal, _>::new(transport, || {
        assert!(State::poll_queue_notified(&state, 0));
        let mut backend = state.lock().unwrap();
        backend.complete_inout_command(0, |mut req| {
            assert_eq!(req.len(), 32);
            let page = u64::from_le_bytes(req[..8].try_into().unwrap());
            assert_ne!(page, 0);
            assert_eq!(page % crate::PAGE_SIZE as u64, 0);
            assert_eq!(&req[8..24], &[0; 16]);
            req[24] = 0;
            req
        });
        // The device may publish a later count before probe installs its IRQ.
        backend.config_space[0] = 1_500;
        false
    })
    .unwrap();
    assert_eq!(device.baseline_ns(), 1_000);
    assert_eq!(device.total_suspend_ns(), Ok(1_500));
    let total_ns: u64 = 52_758_098_925;
    {
        let mut state = state.lock().unwrap();
        state.config_space = [total_ns as u32, (total_ns >> 32) as u32, 450, 0];
        state.config_generation += 1;
        state.config_interrupt_pending = true;
    }
    assert_eq!(
        device.ack_interrupt().bits(),
        InterruptStatus::DEVICE_CONFIGURATION_INTERRUPT.bits()
    );
    assert!(device.ack_interrupt().is_empty());
    assert_eq!(device.total_suspend_ns(), Ok(total_ns));
    assert_eq!(device.total_suspend_ns(), Ok(total_ns));
    drop(device);
    let state = state.lock().unwrap();
    assert_eq!(state.queues[0].size, 0);
    assert_eq!(state.status_history.last(), Some(&DeviceStatus::empty()));
}

#[test]
fn stalled_registration_acknowledges_reset_and_reclaims_queue() {
    let (transport, state) = transport(VERSION_1 | INJECT_SLEEP);
    let error = VirtIOPvClock::<FakeHal, _>::new(transport, || {
        state.lock().unwrap().reset_reads_remaining = 2;
        true
    })
    .err();
    assert_eq!(error, Some(Error::NotReady));
    let state = state.lock().unwrap();
    assert_eq!(state.queues[0].size, 0);
    assert_eq!(state.status_history.last(), Some(&DeviceStatus::empty()));
    assert_eq!(state.reset_reads_remaining, 0);
}

#[test]
fn registration_requires_the_status_byte_but_not_trailing_padding() {
    for (used_len, status, expected) in [
        (0, 0, Some(Error::IoError)),
        (24, 0, Some(Error::IoError)),
        (25, 0, None),
        (25, 1, Some(Error::IoError)),
        (31, 0, None),
        (32, 0, None),
        (32, 1, Some(Error::IoError)),
    ] {
        let mut response = [0; 32];
        response[24] = status;
        let (transport, state) = transport(VERSION_1 | INJECT_SLEEP);
        let error = VirtIOPvClock::<FakeHal, _>::new(transport, || {
            assert!(State::poll_queue_notified(&state, 0));
            state.lock().unwrap().write_to_queue::<1>(0, &response[..used_len]);
            false
        })
        .err();
        assert_eq!(error, expected, "used_len={used_len}, status={status}");
        assert_eq!(state.lock().unwrap().queues[0].size, 0);
    }
}

#[test]
fn injection_feature_is_required_before_touching_the_queue() {
    let (transport, state) = transport(VERSION_1);
    let error = VirtIOPvClock::<FakeHal, _>::new(transport, || panic!("unexpected wait")).err();
    assert_eq!(error, Some(Error::Unsupported));
    assert_eq!(state.lock().unwrap().queues[0].size, 0);
}

#[test]
fn fixed_generation_cannot_mix_halves_across_rollover() {
    let (transport, state) = transport(VERSION_1 | INJECT_SLEEP);
    let device = VirtIOPvClock::<FakeHal, _>::new(transport, || {
        assert!(State::poll_queue_notified(&state, 0));
        state.lock().unwrap().write_to_queue::<1>(0, &[0; 32]);
        false
    })
    .unwrap();
    {
        let mut state = state.lock().unwrap();
        state.config_space = [u32::MAX - 15, 0, 450, 0];
        state.config_changes.push_back((0, [7, 1, 450, 0]));
    }
    assert_eq!(device.total_suspend_ns(), Ok(0x1_0000_0007));
    assert_eq!(state.lock().unwrap().config_generation, 0);

    // A busy producer can also advance on every read. Bound the work in the
    // config interrupt and leave the update for the next stable sample.
    {
        let mut state = state.lock().unwrap();
        state.config_changes.extend((2..=128).map(|hi| (0, [9, hi, 450, 0])));
    }
    assert_eq!(device.total_suspend_ns(), Err(Error::NotReady));
    let last_total = {
        let mut state = state.lock().unwrap();
        state.config_changes.clear();
        (u64::from(state.config_space[1]) << 32) | u64::from(state.config_space[0])
    };
    assert_eq!(device.total_suspend_ns(), Ok(last_total));
}

#[test]
fn unacknowledged_reset_quarantines_dma_and_blocks_rebind() {
    let features = VERSION_1 | INJECT_SLEEP;
    let (first, state) = transport(features);
    let error = VirtIOPvClock::<FakeHal, _>::new(first, || {
        // Arm a stuck reset only after registration published the descriptor.
        let mut state = state.lock().unwrap();
        if !state.queues[0].notified.load(Ordering::Acquire) {
            return false;
        }
        state.reset_reads_remaining = usize::MAX;
        true
    })
    .err();
    assert_eq!(error, Some(Error::NotReady));
    let original = {
        let state = state.lock().unwrap();
        assert_eq!(state.queues[0].size, 1);
        assert_ne!(state.queues[0].descriptors, 0);
        state.queues[0].descriptors
    };
    let second = FakeTransport {
        device_type: DeviceType::PvClock,
        max_queue_size: 1,
        device_features: features,
        state: state.clone(),
    };
    let error = VirtIOPvClock::<FakeHal, _>::new(second, || true).err();
    assert_eq!(error, Some(Error::NotReady));
    let state = state.lock().unwrap();
    assert_eq!(state.queues[0].descriptors, original);
    assert_eq!(state.status_history.last(), Some(&DeviceStatus::empty()));
}
