// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use driver_os_api::{IrqTrigger, Virq};
use unittest::{assert, assert_eq};
use virtio_drivers::{
    config::ReadOnly,
    transport::{DeviceType, InterruptStatus},
};
use vsock::{VsockAddr, VsockConnId, VsockConnectionInfo};

use super::*;
use crate::mock_virtio::{MockHal, MockTransport};

/// Records `notify_progress` calls so tests can assert wakeups.
struct RecordingNotifier {
    count: AtomicUsize,
}

impl RecordingNotifier {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            count: AtomicUsize::new(0),
        })
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }
}

impl VsockEventNotifier for RecordingNotifier {
    fn notify_progress(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
    }
}

/// Builds an IRQ-backed device and hands back the mock's shared counters so a
/// test can assert ISR acknowledgement without reaching into the transport.
fn irq_test_device(virq: usize) -> (
    VirtIoVsockDev<MockHal, MockTransport>,
    Arc<AtomicUsize>,
    Arc<AtomicUsize>,
) {
    let mut transport = MockTransport::new_with_type(DeviceType::Socket);
    transport.max_queue_size = QUEUE_SIZE as u32;
    transport
        .write_config_space(0, ReadOnly::new(66u32))
        .unwrap();
    let ack_count = Arc::clone(&transport.interrupt_ack_count);
    let status = Arc::clone(&transport.interrupt_status);
    let dev = VirtIoVsockDev::<MockHal, MockTransport>::try_new_with_irq(
        transport,
        IrqResource::plain(Virq::new(virq), IrqTrigger::LevelHigh),
    )
    .unwrap();
    (dev, ack_count, status)
}

/// Measures how many data TX buffers can still be allocated.
fn count_free_tx_bufs(dev: &VirtIoVsockDev<MockHal, MockTransport>) -> usize {
    let mut bufs = Vec::new();
    while let Ok(tx_buf) = dev.alloc_tx_buf() {
        bufs.push(tx_buf);
    }
    let count = bufs.len();
    for tx_buf in bufs {
        dev.release_tx_buf(tx_buf);
    }
    count
}

fn set_interrupt_status(status: &Arc<AtomicUsize>, value: InterruptStatus) {
    status.store(usize::try_from(value.bits()).unwrap(), Ordering::Relaxed);
}

fn test_device() -> VirtIoVsockDev<MockHal, MockTransport> {
    let mut transport = MockTransport::new_with_type(DeviceType::Socket);
    transport.max_queue_size = QUEUE_SIZE as u32;
    transport
        .write_config_space(0, ReadOnly::new(66u32))
        .unwrap();
    VirtIoVsockDev::<MockHal, MockTransport>::try_new(transport).unwrap()
}

fn test_connection_info() -> VsockConnectionInfo {
    let mut info = VsockConnectionInfo::new(VsockConnId {
        peer_addr: VsockAddr { cid: 2, port: 1234 },
        local_port: 4321,
    });
    info.buf_alloc = 1024;
    info.peer_buf_alloc = 1024;
    info
}

fn test_connection() -> ConnectionInfo {
    VirtIoVsockDev::<MockHal, MockTransport>::to_connection_info(&test_connection_info())
}


fn fill_tx_buf(dev: &VirtIoVsockDev<MockHal, MockTransport>, payload: &[u8]) -> VsockTxBuf {
    let mut tx_buf = dev.alloc_tx_buf().unwrap();
    let payload_len = payload.len().min(tx_buf.payload_capacity());
    tx_buf.set_payload_len(payload_len).unwrap();
    tx_buf
        .payload_mut()
        .copy_from_slice(&payload[..payload_len]);
    tx_buf
}

fn send_test_bytes(
    dev: &VirtIoVsockDev<MockHal, MockTransport>,
    info: &VsockConnectionInfo,
    payload: &[u8],
) -> DriverResult<usize> {
    let tx_buf = fill_tx_buf(dev, payload);
    let payload_len = tx_buf.payload_len();
    dev.submit_tx_buf(info, tx_buf)?;
    Ok(payload_len)
}

#[unittest::def_test]
fn tx_buf_owns_its_payload() {
    let dev = test_device();
    let mut payload = vec![1, 2, 3, 4];
    let mut tx_buf = dev.alloc_tx_buf().unwrap();
    tx_buf.set_payload_len(payload.len()).unwrap();
    tx_buf.payload_mut().copy_from_slice(&payload);
    payload[0] = 9;

    assert_eq!(tx_buf.payload(), &[1, 2, 3, 4]);
    dev.release_tx_buf(tx_buf);
}

#[unittest::def_test]
fn tx_bufs_can_be_in_flight_together() {
    let dev = test_device();
    let connection_info = test_connection();

    let first_token = dev
        .queue_tx_buf(
            fill_tx_buf(&dev, b"first"),
            &connection_info,
            VsockTxPacketKind::Data { payload_len: 5 },
        )
        .unwrap();
    let second_token = dev
        .queue_tx_buf(
            fill_tx_buf(&dev, b"second"),
            &connection_info,
            VsockTxPacketKind::Data { payload_len: 6 },
        )
        .unwrap();

    assert_ne!(first_token, second_token);
    let inner = dev.state.inner.lock();
    let bufs = dev.tx_bufs.lock();
    assert!(bufs.tx_bufs[usize::from(first_token)].is_some());
    assert!(bufs.tx_bufs[usize::from(second_token)].is_some());
    assert_eq!(inner.available_tx_descriptors(), QUEUE_SIZE - 2);
}

#[unittest::def_test]
fn data_send_returns_after_submission() {
    let dev = test_device();
    let info = test_connection_info();

    assert_eq!(send_test_bytes(&dev, &info, b"hello"), Ok(5));
    assert_eq!(
        dev.tx_bufs
            .lock()
            .tx_bufs
            .iter()
            .filter(|packet| packet.is_some())
            .count(),
        1
    );
}

#[unittest::def_test]
fn data_send_is_all_or_nothing_for_peer_credit() {
    let dev = test_device();
    let mut info = test_connection_info();
    info.peer_buf_alloc = 100;
    let credit_limited = vec![0; 200];

    assert!(matches!(
        send_test_bytes(&dev, &info, &credit_limited),
        Err(DriverError::WouldBlock)
    ));
    assert_eq!(
        dev.tx_bufs
            .lock()
            .tx_bufs
            .iter()
            .filter(|packet| packet.is_some())
            .count(),
        0
    );

    assert_eq!(send_test_bytes(&dev, &info, &credit_limited[..100]), Ok(100));
    assert_eq!(
        dev.tx_bufs
            .lock()
            .tx_bufs
            .iter()
            .find_map(|packet| packet.as_ref())
            .unwrap()
            .frame()
            .len(),
        VSOCK_HEADER_SIZE + 100
    );
}

#[unittest::def_test]
fn data_send_caps_packet_at_stream_chunk_size() {
    let dev = test_device();
    let mut info = test_connection_info();
    info.peer_buf_alloc = 256 * 1024;
    let oversized = vec![0; 100 * 1024];

    // The helper mirrors the stream layer's 64 KiB chunking, not the
    // transport-side rejection covered by the next test.
    assert_eq!(send_test_bytes(&dev, &info, &oversized), Ok(64 * 1024));
}

#[unittest::def_test]
fn submit_tx_buf_rejects_payload_above_transport_limit() {
    let dev = test_device();
    let mut info = test_connection_info();
    info.peer_buf_alloc = 256 * 1024;

    // Reset the header to zero so the payload can exceed TX_MAX_PAYLOAD_SIZE
    // while still fitting within the slot.  submit_tx_buf must reject this at
    // the transport layer (payload_len > TX_MAX_PAYLOAD_SIZE), before the
    // packet reaches the virtqueue.
    let mut tx_buf = dev.alloc_tx_buf().unwrap();
    tx_buf.reset();
    tx_buf.set_payload_len(TX_MAX_PAYLOAD_SIZE + 1).unwrap();

    assert!(matches!(
        dev.submit_tx_buf(&info, tx_buf),
        Err(DriverError::InvalidInput)
    ));
    assert_eq!(
        dev.tx_bufs
            .lock()
            .tx_bufs
            .iter()
            .filter(|packet| packet.is_some())
            .count(),
        0
    );
    // The rejected buffer is returned to the transport free list.
    assert!(dev.alloc_tx_buf().is_ok());
}

#[unittest::def_test]
fn data_send_reserves_packet_capacity_for_control() {
    let dev = test_device();
    let info = test_connection_info();
    let mut data_packets = Vec::new();

    for _ in 0..(QUEUE_SIZE - TX_CONTROL_RESERVED_BUFS) {
        data_packets.push(dev.alloc_tx_buf().unwrap());
    }
    assert!(matches!(dev.alloc_tx_buf(), Err(DriverError::WouldBlock)));

    let control_buf = dev.take_free_tx_buf(false).unwrap();
    assert!(matches!(
        dev.take_free_tx_buf(false),
        Err(DriverError::WouldBlock)
    ));
    dev.release_tx_buf(control_buf);
    for tx_buf in data_packets {
        dev.release_tx_buf(tx_buf);
    }
    assert_eq!(send_test_bytes(&dev, &info, b"x"), Ok(1));
}

#[unittest::def_test]
fn tx_buf_pool_reuses_fixed_slot_storage_and_is_bounded() {
    let dev = test_device();
    let payload = vec![0x5a; 64 * 1024];
    let tx_buf = fill_tx_buf(&dev, &payload);
    assert_eq!(tx_buf.payload_len(), 64 * 1024);
    dev.release_tx_buf(tx_buf);

    let mut tx_bufs = Vec::new();
    for _ in 0..QUEUE_SIZE {
        tx_bufs.push(dev.take_free_tx_buf(false).unwrap());
    }
    assert!(matches!(
        dev.take_free_tx_buf(false),
        Err(DriverError::WouldBlock)
    ));
    for tx_buf in tx_bufs {
        dev.release_tx_buf(tx_buf);
    }
    assert!(dev.can_send());
}

#[unittest::def_test]
fn set_event_notifier_installs_replaces_and_detaches() {
    let (dev, _ack_count, status) = irq_test_device(42);
    let first = RecordingNotifier::new();
    let second = RecordingNotifier::new();
    let handler = dev.irq_handler().unwrap();

    dev.set_event_notifier(Some(first.clone())).unwrap();
    set_interrupt_status(&status, InterruptStatus::QUEUE_INTERRUPT);
    assert_eq!(handler.handle(42), IrqEvent::HANDLED);
    assert_eq!(first.count(), 1);

    // A replacement retires the old notifier: only the new one is woken.
    dev.set_event_notifier(Some(second.clone())).unwrap();
    set_interrupt_status(&status, InterruptStatus::QUEUE_INTERRUPT);
    assert_eq!(handler.handle(42), IrqEvent::HANDLED);
    assert_eq!(first.count(), 1);
    assert_eq!(second.count(), 1);

    // After `None` returns, no notifier is invoked again.
    dev.set_event_notifier(None).unwrap();
    set_interrupt_status(&status, InterruptStatus::QUEUE_INTERRUPT);
    assert_eq!(handler.handle(42), IrqEvent::HANDLED);
    assert_eq!(first.count(), 1);
    assert_eq!(second.count(), 1);
}

#[unittest::def_test]
fn irq_backed_device_reports_raw_virq() {
    let (dev, _ack_count, _status) = irq_test_device(42);
    assert_eq!(dev.irq(), Some(42));

    let polled = test_device();
    assert_eq!(polled.irq(), None);
    // A polled device has no IRQ handler to hand out.
    assert!(matches!(
        polled.irq_handler(),
        Err(DriverError::Unsupported)
    ));
}

#[unittest::def_test]
fn irq_handler_ignores_foreign_irq_without_ack() {
    let (dev, ack_count, status) = irq_test_device(42);
    let notifier = RecordingNotifier::new();
    dev.set_event_notifier(Some(notifier.clone())).unwrap();
    set_interrupt_status(&status, InterruptStatus::QUEUE_INTERRUPT);
    let handler = dev.irq_handler().unwrap();

    // A shared level-triggered line may fire for another device.
    assert_eq!(handler.handle(7), IrqEvent::NOT_HANDLED);
    assert_eq!(ack_count.load(Ordering::Relaxed), 0);
    assert_eq!(notifier.count(), 0);
}

#[unittest::def_test]
fn irq_handler_with_empty_isr_is_not_handled() {
    let (dev, ack_count, status) = irq_test_device(42);
    let notifier = RecordingNotifier::new();
    dev.set_event_notifier(Some(notifier.clone())).unwrap();
    // No interrupt status latched: the acknowledgement reads an empty ISR.
    set_interrupt_status(&status, InterruptStatus::empty());
    let handler = dev.irq_handler().unwrap();

    assert_eq!(handler.handle(42), IrqEvent::NOT_HANDLED);
    assert_eq!(ack_count.load(Ordering::Relaxed), 1);
    assert_eq!(notifier.count(), 0);
}

#[unittest::def_test]
fn irq_handler_acknowledges_and_wakes_on_queue_interrupt() {
    let (dev, ack_count, status) = irq_test_device(42);
    let notifier = RecordingNotifier::new();
    dev.set_event_notifier(Some(notifier.clone())).unwrap();
    set_interrupt_status(&status, InterruptStatus::QUEUE_INTERRUPT);
    let handler = dev.irq_handler().unwrap();

    let free_before = count_free_tx_bufs(&dev);
    assert_eq!(handler.handle(42), IrqEvent::HANDLED);
    assert_eq!(ack_count.load(Ordering::Relaxed), 1);
    assert_eq!(notifier.count(), 1);

    // The handler must not submit or reclaim TX buffers.
    assert_eq!(count_free_tx_bufs(&dev), free_before);

    // A spurious second invocation observes an empty ISR and does not re-wake.
    assert_eq!(handler.handle(42), IrqEvent::NOT_HANDLED);
    assert_eq!(notifier.count(), 1);
}

#[unittest::def_test]
fn irq_handler_wakes_on_config_interrupt_without_config_handling() {
    let (dev, _ack_count, status) = irq_test_device(42);
    let notifier = RecordingNotifier::new();
    dev.set_event_notifier(Some(notifier.clone())).unwrap();
    // Phase one claims the config bit but does not process config changes.
    set_interrupt_status(&status, InterruptStatus::DEVICE_CONFIGURATION_INTERRUPT);
    let handler = dev.irq_handler().unwrap();

    assert_eq!(handler.handle(42), IrqEvent::HANDLED);
    assert_eq!(notifier.count(), 1);
}

#[unittest::def_test]
fn irq_handler_without_notifier_is_handled() {
    let (dev, ack_count, status) = irq_test_device(42);
    // No notifier installed: acknowledge and claim without a wakeup.
    set_interrupt_status(&status, InterruptStatus::QUEUE_INTERRUPT);
    let handler = dev.irq_handler().unwrap();

    assert_eq!(handler.handle(42), IrqEvent::HANDLED);
    assert_eq!(ack_count.load(Ordering::Relaxed), 1);
}
