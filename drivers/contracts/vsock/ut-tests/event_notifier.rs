// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

use driver_base::{Device, DeviceKind, DriverError, DriverResult};
use unittest::{assert, assert_eq};

use crate::{VsockConnectionInfo, VsockDevice, VsockEventNotifier, VsockTxBuf, VsockTransportEvent};

/// Counts `notify_progress` invocations so tests can assert delivery.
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

/// A transport that keeps the installed notifier and can simulate the
/// IRQ-side notification that a real driver would issue.
struct RecordingDev {
    notifier: kspin::SpinNoIrq<Option<Arc<dyn VsockEventNotifier>>>,
    /// Counts calls to any `VsockDevice` method, so a test can prove the
    /// notification path never re-enters the device from IRQ context.
    device_method_calls: AtomicUsize,
}

impl RecordingDev {
    fn new() -> Self {
        Self {
            notifier: kspin::SpinNoIrq::new(None),
            device_method_calls: AtomicUsize::new(0),
        }
    }

    fn device_method_calls(&self) -> usize {
        self.device_method_calls.load(Ordering::Relaxed)
    }

    /// Simulates the hard-IRQ path: clone under the lock, invoke outside it.
    fn simulate_irq_progress(&self) {
        let notifier = self.notifier.lock().clone();
        if let Some(notifier) = notifier {
            notifier.notify_progress();
        }
    }
}

impl Device for RecordingDev {
    fn name(&self) -> &str {
        "recording-vsock"
    }

    fn device_kind(&self) -> DeviceKind {
        DeviceKind::Vsock
    }
}

impl VsockDevice for RecordingDev {
    fn guest_cid(&self) -> u64 {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        0
    }

    fn listen(&self, _port: u32) {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
    }

    fn unlisten(&self, _port: u32) {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
    }

    fn connect(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn accept(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn force_close(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn alloc_tx_buf(&self) -> DriverResult<VsockTxBuf> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Err(DriverError::WouldBlock)
    }

    fn submit_tx_buf(&self, _info: &VsockConnectionInfo, _tx_buf: VsockTxBuf) -> DriverResult<()> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn request_credit(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn can_send(&self) -> bool {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        false
    }

    fn recycle_tx(&self) -> DriverResult<usize> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(0)
    }

    fn shutdown(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn credit_update(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn set_event_notifier(
        &self,
        notifier: Option<Arc<dyn VsockEventNotifier>>,
    ) -> DriverResult {
        *self.notifier.lock() = notifier;
        Ok(())
    }

    fn poll_event(
        &self,
        _handler: &mut dyn FnMut(VsockTransportEvent, &[u8]) -> DriverResult<()>,
    ) -> DriverResult<bool> {
        self.device_method_calls.fetch_add(1, Ordering::Relaxed);
        Ok(false)
    }
}

#[unittest::def_test]
fn default_notifier_is_unsupported() {
    // A transport that does not override `set_event_notifier` must report
    // `Unsupported` so consumers never enter an event-only wait on a driver
    // that will never wake them.
    struct PollingOnlyDev;

    impl Device for PollingOnlyDev {
        fn name(&self) -> &str {
            "polling-only"
        }

        fn device_kind(&self) -> DeviceKind {
            DeviceKind::Vsock
        }
    }

    impl VsockDevice for PollingOnlyDev {
        fn guest_cid(&self) -> u64 {
            0
        }

        fn listen(&self, _port: u32) {}

        fn unlisten(&self, _port: u32) {}

        fn connect(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
            Ok(())
        }

        fn accept(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
            Ok(())
        }

        fn force_close(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
            Ok(())
        }

        fn alloc_tx_buf(&self) -> DriverResult<VsockTxBuf> {
            Err(DriverError::NoMemory)
        }

        fn submit_tx_buf(
            &self,
            _info: &VsockConnectionInfo,
            _tx_buf: VsockTxBuf,
        ) -> DriverResult<()> {
            Ok(())
        }

        fn request_credit(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
            Ok(())
        }

        fn can_send(&self) -> bool {
            false
        }

        fn recycle_tx(&self) -> DriverResult<usize> {
            Ok(0)
        }

        fn shutdown(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
            Ok(())
        }

        fn credit_update(&self, _info: &VsockConnectionInfo) -> DriverResult<()> {
            Ok(())
        }

        fn poll_event(
            &self,
            _handler: &mut dyn FnMut(VsockTransportEvent, &[u8]) -> DriverResult<()>,
        ) -> DriverResult<bool> {
            Ok(false)
        }
    }

    let dev = PollingOnlyDev;
    let result = dev.set_event_notifier(Some(RecordingNotifier::new()));
    assert!(matches!(result, Err(DriverError::Unsupported)));
}

#[unittest::def_test]
fn notifier_can_be_installed_replaced_and_detached() {
    let dev = RecordingDev::new();
    let first = RecordingNotifier::new();
    let second = RecordingNotifier::new();

    dev.set_event_notifier(Some(first.clone())).unwrap();
    dev.simulate_irq_progress();
    assert_eq!(first.count(), 1);
    assert_eq!(second.count(), 0);

    // Replacing installs the new notifier and retires the old one.
    dev.set_event_notifier(Some(second.clone())).unwrap();
    dev.simulate_irq_progress();
    assert_eq!(first.count(), 1);
    assert_eq!(second.count(), 1);

    // After detach the old notifier must never be called again.
    dev.set_event_notifier(None).unwrap();
    dev.simulate_irq_progress();
    assert_eq!(first.count(), 1);
    assert_eq!(second.count(), 1);

    // The notification path never re-enters the device from IRQ context.
    assert_eq!(dev.device_method_calls(), 0);
}

#[unittest::def_test]
fn notifier_trait_object_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<Arc<dyn VsockEventNotifier>>();
    assert_send_sync::<RecordingNotifier>();
}
