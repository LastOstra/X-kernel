// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};

use driver_os_api::{IrqHandler, IrqHandlerToken, IrqOp, IrqResource, IrqTrigger, ResError, Virq};
use unittest::{assert, assert_eq, def_test};

use super::*;
use crate::mock_virtio::{MockHal, MockTransport};
use crate::ops_shell::OpsShell;

// c4 note: the legacy global net-IRQ dispatch table (NET_IRQ_HANDLES /
// REGISTERED_NET_IRQS / handle_virtio_net_irq) and its mechanism tests
// retired with this knife. The shared-line refcount semantics those
// tests covered now live where they belong — the provider (kirq shared
// actions, tested in the kirq crate) — and the per-device ack+dispatch
// is the shell shim's job, pinned below through the real establishment
// path (test_rx_irq_wakes_scheduler_via_shell_shim).

type NetOps = OpsShell<MockTransport, MockHal, virtio_drivers::StaticHal<MockHal>, 32>;

fn net_shell(transport: MockTransport, irq: Option<IrqResource>) -> NetOps {
    NetOps::new(transport, irq, virtio_drivers::StaticHal::default(), &CAPTURE)
}

struct CaptureIrq {
    last: kspin::SpinNoIrq<Option<Arc<dyn IrqHandler>>>,
    /// Registration attempts (c8: makes "registered then released"
    /// distinguishable from "never registered" in the leak pins).
    requests: AtomicUsize,
}
// SAFETY: lock-guarded handler storage; the shim closure is Send+Sync.
unsafe impl Send for CaptureIrq {}
// SAFETY: same storage, accessed under the lock.
unsafe impl Sync for CaptureIrq {}
impl IrqOp for CaptureIrq {
    fn request_irq(
        &self,
        _irq: IrqResource,
        handler: Arc<dyn IrqHandler>,
    ) -> Result<IrqHandlerToken, ResError> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        *self.last.lock() = Some(handler);
        Ok(IrqHandlerToken::shared_action(1))
    }
    fn release_irq(&self, _irq: IrqResource, _token: IrqHandlerToken) {
        *self.last.lock() = None;
    }
    fn set_irq_enabled(&self, _irq: IrqResource, _enabled: bool) {}
}
static CAPTURE: CaptureIrq = CaptureIrq {
    last: kspin::SpinNoIrq::new(None),
    requests: AtomicUsize::new(0),
};
const TEST_IRQ: IrqResource = IrqResource::plain(Virq::new(77), IrqTrigger::LevelHigh);

struct MockRxScheduler {
    schedules: AtomicUsize,
}

impl NetRxScheduler for MockRxScheduler {
    fn schedule_rx(&self) {
        self.schedules.fetch_add(1, Ordering::Relaxed);
    }
}

#[def_test(serial)]
fn test_failed_try_new_does_not_leak_irq_handle() {
    // Two honest halves (c8, xreview Lbbed3aff3): the early rejection
    // cannot exercise release-after-registration (it fails BEFORE find_vqs
    // ever runs — the old single-assert version conflated the two), so the
    // post-registration cleanup lane is pinned separately below through
    // the same del_vqs path the try_new failure branches take.
    *CAPTURE.last.lock() = None;
    CAPTURE.requests.store(0, Ordering::Relaxed);
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    // Device advertises a queue ceiling (16) below the driver's compiled
    // QS (32): the max_queue_size pre-check rejects before any queue
    // establishment — and with it, before any ISR registration (c4: the
    // interrupt now lives inside find_vqs, so an early rejection provably
    // leaks no handler).
    transport.max_queue_size = 16;
    let dev = VirtIoNetDev::<NetOps, 32>::try_new(net_shell(transport, Some(TEST_IRQ)));
    assert!(
        matches!(dev, Err(DriverError::Unsupported)),
        "sub-QS device ceiling must reject before establishment"
    );
    assert!(
        CAPTURE.last.lock().is_none(),
        "pre-establishment rejection registers no ISR"
    );
    assert_eq!(
        CAPTURE.requests.load(Ordering::Relaxed),
        0,
        "no registration was even attempted before the ceiling check"
    );

    // Post-registration cleanup lane: find_vqs registers the shim, and
    // del_vqs (exactly what every try_new failure branch after find_vqs
    // calls) must release it — observed through the capture provider.
    *CAPTURE.last.lock() = None;
    CAPTURE.requests.store(0, Ordering::Relaxed);
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    transport.max_queue_size = 64;
    let mut shell = net_shell(transport, Some(TEST_IRQ));
    shell.begin_init(SUPPORTED_FEATURES);
    let queues = shell
        .find_vqs(&[
            QueueSpec {
                index: QUEUE_RECEIVE,
                depth: 32,
                mode: IrqMode::Irq(Arc::new(|| {})),
            },
            QueueSpec {
                index: QUEUE_TRANSMIT,
                depth: 32,
                mode: IrqMode::Polled,
            },
        ])
        .expect("establishment");
    assert_eq!(CAPTURE.requests.load(Ordering::Relaxed), 1);
    assert!(CAPTURE.last.lock().is_some(), "shim registered");
    shell.del_vqs(queues);
    assert!(
        CAPTURE.last.lock().is_none(),
        "del_vqs must release the registered ISR (the failure-branch lane)"
    );
}

#[def_test(serial)]
fn test_rx_scheduler_requires_registered_irq_but_allows_detach() {
    *CAPTURE.last.lock() = None;
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    transport.max_queue_size = 64;
    // Polling shell (no irq): scheduler attach is refused.
    let dev = VirtIoNetDev::<NetOps, 32>::try_new(net_shell(transport, None)).unwrap();
    let scheduler = Arc::new(MockRxScheduler {
        schedules: AtomicUsize::new(0),
    });
    assert!(matches!(
        dev.set_rx_scheduler(Some(scheduler.clone())),
        Err(DriverError::Unsupported)
    ));
    assert!(dev.set_rx_scheduler(None).is_ok());
    drop(dev);
}

#[def_test(serial)]
fn test_recv_acknowledges_interrupt_in_poll_mode() {
    *CAPTURE.last.lock() = None;
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    transport.max_queue_size = 64;
    let ack_count = transport.interrupt_ack_count.clone();
    let dev = VirtIoNetDev::<NetOps, 32>::try_new(net_shell(transport, None)).unwrap();
    // Polling mode: recv owns the ISR acknowledge inline (D2 fallback).
    // Exact count, not >= 1 (c8 xreview L9f6d7a96): every recv call must
    // acknowledge exactly once — repeated or extra acks must fail here.
    let before = ack_count.load(Ordering::Relaxed);
    assert!(matches!(dev.recv(), Err(DriverError::WouldBlock)));
    assert_eq!(
        ack_count.load(Ordering::Relaxed),
        before + 1,
        "poll-mode recv must acknowledge exactly once"
    );
    drop(dev);
}

#[def_test(serial)]
fn test_recv_leaves_interrupt_ack_to_registered_handler() {
    *CAPTURE.last.lock() = None;
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    transport.max_queue_size = 64;
    let ack_count = transport.interrupt_ack_count.clone();
    let dev = VirtIoNetDev::<NetOps, 32>::try_new(net_shell(transport, Some(TEST_IRQ))).unwrap();
    let before = ack_count.load(Ordering::Relaxed);
    assert!(matches!(dev.recv(), Err(DriverError::WouldBlock)));
    // IRQ-backed: recv must NOT consume a pending event via inline ack.
    assert_eq!(ack_count.load(Ordering::Relaxed), before);
    drop(dev);
}

#[def_test(serial)]
fn test_rx_irq_wakes_scheduler_via_shell_shim() {
    // The replacement for the retired dispatch-table tests: a queued IRQ
    // event goes through the REAL production path — shell shim (ack +
    // queue-interrupt filter) → rx callback → scheduler wake.
    *CAPTURE.last.lock() = None;
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    transport.max_queue_size = 64;
    transport.interrupt_status.store(1, Ordering::Relaxed); // QUEUE_INTERRUPT
    let dev =
        VirtIoNetDev::<NetOps, 32>::try_new(net_shell(transport, Some(TEST_IRQ))).unwrap();
    let scheduler = Arc::new(MockRxScheduler {
        schedules: AtomicUsize::new(0),
    });
    dev.set_rx_scheduler(Some(scheduler.clone())).unwrap();
    let handler = CAPTURE.last.lock().clone().expect("shim registered");
    let event = handler.handle(0);
    assert!(event.handled(), "queue interrupt is claimed by the shim");
    assert_eq!(scheduler.schedules.load(Ordering::Relaxed), 1);
    // Empty status (spurious line): shim reports NOT_HANDLED, no wake.
    let event = handler.handle(0);
    assert!(!event.handled(), "empty status stays NOT_HANDLED");
    assert_eq!(scheduler.schedules.load(Ordering::Relaxed), 1, "no spurious wake");
    drop(dev);
    assert!(CAPTURE.last.lock().is_none(), "close released the ISR");
}

#[def_test]
fn test_virtio_net_concurrency_traits() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<VirtIoNetDev<NetOps, 32>>();
}

#[def_test(serial)]
fn detached_scheduler_stops_wakes_but_data_plane_survives() {
    // c4-3 retire ordering race pin (hardening 3 companion): with the
    // scheduler detached (knet thread retired first), late completions
    // still wake NOTHING — no dangling dispatch into a dead executor —
    // while the data plane keeps working for the closing path (recv
    // drains what the device posted). This is the invariant the knet
    // remove order (scheduler-stop before queue teardown) depends on.
    *CAPTURE.last.lock() = None;
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    transport.max_queue_size = 64;
    // Keep the transport's status register handle before construction
    // consumes the transport into the shell: the shim acks through the
    // shared core, so raising the bit here is the real "late completion".
    let status = transport.interrupt_status.clone();
    let scheduler = Arc::new(MockRxScheduler {
        schedules: AtomicUsize::new(0),
    });
    let dev =
        VirtIoNetDev::<NetOps, 32>::try_new(net_shell(transport, Some(TEST_IRQ))).unwrap();
    dev.set_rx_scheduler(Some(scheduler.clone())).unwrap();
    let handler = CAPTURE.last.lock().clone().expect("shim registered");
    // Attach-side control first: a raised bit DOES wake (proves the
    // wake path is live, so the detach assertion below cannot pass by
    // a dead harness).
    status.store(1, Ordering::Relaxed);
    let event = handler.handle(0);
    assert!(event.handled(), "control: attached wake path fires");
    assert_eq!(scheduler.schedules.load(Ordering::Relaxed), 1);
    // Detach (the retire point), then fire the IRQ path late.
    dev.set_rx_scheduler(None).unwrap();
    status.store(1, Ordering::Relaxed);
    let event = handler.handle(0);
    assert!(
        event.handled(),
        "the shim still acknowledges (device line serviced)"
    );
    assert_eq!(
        scheduler.schedules.load(Ordering::Relaxed),
        1,
        "detached scheduler receives no wakes"
    );
    // Data-plane ENTRY liveness (r9, xreview Ld03e56a16 scoping): after the
    // detach, recv must still be callable and answer through the normal
    // empty-queue lane (WouldBlock — a dead or panicking data plane fails
    // here). Full drain-a-posted-frame coverage lives with the ring-owning
    // fixtures (blk/rng shell tests drive complete recv-equivalents); this
    // net fixture has no vring, so the claim is scoped to what it observes.
    // Deterministic: no frame was posted, so the closed-scheduler recv
    // must answer through the empty-queue lane (an either-arm matcher
    // could never fail — r8 xreview Ld03e56a16).
    assert!(matches!(dev.recv(), Err(DriverError::WouldBlock)));
    drop(dev);
}

#[def_test]
fn msix_direct_dispatch_wakes_without_the_isr_register() {
    // c8 pin (xreview Ldd04039): under MSI-X the shared ISR register is
    // invalid (virtio 1.x §2.1.2 — QEMU writing it is tolerated behavior,
    // not contractual). With the shell declared vector-mode, a fire on an
    // EMPTY status register must still dispatch the rx callback (vector =
    // queue meaning), and must not read the ISR at all.
    //
    // Bell / negative control: without `with_interrupt_delivery(DirectScan)` the same
    // empty-status fire answers NOT_HANDLED (the INTx lane above,
    // test_rx_irq_wakes_scheduler_via_shell_shim, pins that). If the
    // direct branch regressed to gating on the register, the assert below
    // fails — this test cannot pass on the pre-fix dispatch.
    *CAPTURE.last.lock() = None;
    let mut transport = MockTransport::new_with_type(crate::DeviceType::Network);
    transport.features = SUPPORTED_FEATURES;
    transport.max_queue_size = 64;
    transport.interrupt_status.store(0, Ordering::Relaxed); // ISR invalid
    let ops = net_shell(transport, Some(TEST_IRQ)).with_interrupt_delivery(crate::ops_shell::InterruptDelivery::DirectScan);
    let dev = VirtIoNetDev::<NetOps, 32>::try_new(ops).unwrap();
    let scheduler = Arc::new(MockRxScheduler {
        schedules: AtomicUsize::new(0),
    });
    dev.set_rx_scheduler(Some(scheduler.clone())).unwrap();
    let handler = CAPTURE.last.lock().clone().expect("shim registered");
    let event = handler.handle(0);
    assert!(event.handled(), "vector-mode fire is claimed without ISR");
    assert_eq!(
        scheduler.schedules.load(Ordering::Relaxed),
        1,
        "vector meaning alone must wake the scheduler"
    );
    drop(dev);
    assert!(CAPTURE.last.lock().is_none(), "close released the ISR");
}

#[def_test]
fn net_establishment_failures_teardown_established_queues() {
    // r7b/F7 static-shape pin (xreview L6c8df4b4c): every try_new failure
    // after find_vqs must del_vqs the established rings (lost-owner
    // retention would otherwise strand them). A runtime injection lane
    // is unreachable here (pool sizing is exact and the mock alloc never
    // fails), so this is the honest shape check: the staging failure
    // branch is coded with the teardown call.
    let src = include_str!("../src/net.rs");
    let body = src
        .split("fn try_new")
        .nth(1)
        .and_then(|tail| tail.split("\n    }\n").next())
        .expect("try_new body found");
    // Every failure branch inside try_new (after find_vqs succeeded) must
    // both collect the queues and del_vqs them.
    // r9 (xreview L9c46e30b3): adjacency, not counting — every
    // take_queues(&mut state) must be immediately followed (same failure
    // lane) by del_vqs(queues). A lane that takes the queues and merely
    // drops them (the retention leak r7b fixed) fails here even when the
    // raw counts still match.
    let mut pairs = 0;
    let mut rest: &str = body;
    while let Some(idx) = rest.find("take_queues(") {
        let window = &rest[idx..rest.len().min(idx + 200)];
        if window.contains("del_vqs(queues)") {
            pairs += 1;
        }
        rest = &rest[idx + 12..];
    }
    let takes = body.matches("take_queues(").count();
    // r13: the post-DRIVER_OK prefill lane moved into
    // teardown_after_prefill (reset → sweep → take → del_vqs); count it
    // too — a lane may live in a helper, but take and del_vqs must stay
    // adjacent inside whichever body holds them.
    let helper = src
        .split("fn teardown_after_prefill")
        .nth(1)
        .and_then(|tail| tail.split("\nfn ").next())
        .expect("prefill teardown helper found");
    let helper_ok = helper.contains("take_queues(")
        && helper.contains("del_vqs(queues)")
        && helper.find("take_queues(").unwrap() < helper.find("del_vqs(queues)").unwrap();
    assert!(
        takes >= 1 && pairs == takes && helper_ok,
        "every take_queues lane must del_vqs immediately \
         (pairs={pairs} takes={takes} helper_ok={helper_ok})"
    );
}
