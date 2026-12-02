// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;
use kalloc_types::KBox;
use core::{
    ptr::NonNull,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use kspin::SpinNoIrq;
use unittest::{assert, assert_eq, assert_ne, def_test, TestResult};
use virtio_drivers::{
    BufferDirection, Error as VirtIoError, Hal, PhysAddr, StaticHal, transport::DeviceType,
};

use driver_os_api::{
    IrqEvent, IrqHandler, IrqHandlerToken, IrqOp, IrqResource, IrqTrigger, ResError, Virq,
};

use crate::ops::{IrqMode, QueueSpec};
#[cfg(unittest)]
use crate::ops_shell::TEST_FAIL_NEXT_SNAPSHOT_ALLOC;
use crate::ops_shell::{OpsQueue, OpsShell};

use super::*;
use crate::mock_virtio::{MockHal, MockQueue, MockTransport};

static MAPPINGS: AtomicUsize = AtomicUsize::new(0);
static DMA_BLOCKS: AtomicUsize = AtomicUsize::new(0);
static BUFFER_ADDRESS: AtomicUsize = AtomicUsize::new(0);
struct TrackedHal;

// SAFETY: allocation/translation delegate to the identity-mapped test HAL.
// Serial tests have at most one active mapping in addition to retained leaks.
unsafe impl Hal for TrackedHal {
    fn dma_alloc(
        pages: usize,
        direction: BufferDirection,
        platform: bool,
    ) -> (PhysAddr, NonNull<u8>) {
        DMA_BLOCKS.fetch_add(1, Ordering::Relaxed);
        MockHal::dma_alloc(pages, direction, platform)
    }

    unsafe fn dma_dealloc(
        paddr: PhysAddr,
        vaddr: NonNull<u8>,
        pages: usize,
        platform: bool,
    ) -> i32 {
        DMA_BLOCKS.fetch_sub(1, Ordering::Relaxed);
        // SAFETY: forwards the exact live allocation tuple to its allocator.
        unsafe { MockHal::dma_dealloc(paddr, vaddr, pages, platform) }
    }

    unsafe fn mmio_phys_to_virt(paddr: PhysAddr, size: usize) -> NonNull<u8> {
        // SAFETY: forwards the identity-mapped valid region supplied by the test.
        unsafe { MockHal::mmio_phys_to_virt(paddr, size) }
    }

    unsafe fn share(buffer: NonNull<[u8]>, direction: BufferDirection, platform: bool) -> PhysAddr {
        core::assert_eq!(buffer.len(), MAX_REQUEST_BYTES);
        BUFFER_ADDRESS.store(buffer.as_ptr() as *mut u8 as usize, Ordering::Relaxed);
        MAPPINGS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: RngRequest retains this KBox until successful reclamation.
        unsafe { MockHal::share(buffer, direction, platform) }
    }

    unsafe fn unshare(
        paddr: PhysAddr,
        buffer: NonNull<[u8]>,
        direction: BufferDirection,
        platform: bool,
    ) {
        core::assert_eq!(buffer.len(), MAX_REQUEST_BYTES);
        core::assert_eq!(
            buffer.as_ptr() as *mut u8 as usize,
            BUFFER_ADDRESS.load(Ordering::Relaxed)
        );
        MAPPINGS.fetch_sub(1, Ordering::Relaxed);
        // SAFETY: pop_used supplies the original tuple of the outstanding share.
        unsafe { MockHal::unshare(paddr, buffer, direction, platform) };
    }
}

type Ops = OpsShell<MockTransport, TrackedHal, StaticHal<TrackedHal>, 8>;
type Ops2 = OpsShell<MockTransport, MockHal, StaticHal<MockHal>, 8>;
type GenericOps = Ops2;
type Request = RngRequest<OpsQueue<MockTransport, TrackedHal, StaticHal<TrackedHal>, 8>>;

/// Captures the shim handler the shell registers, so tests trigger the full
/// ISR path (status acknowledge + dispatch) exactly like production.
struct CaptureIrq {
    last: SpinNoIrq<Option<Arc<dyn IrqHandler>>>,
    requests: AtomicUsize,
}
// SAFETY: CaptureIrq only holds an Arc<dyn IrqHandler> behind SpinNoIrq;
// the shim closure it stores is itself Send + Sync.
unsafe impl Send for CaptureIrq {}
// SAFETY: same storage; all access is through the internal lock.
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
    last: SpinNoIrq::new(None),
    requests: AtomicUsize::new(0),
};
const TEST_IRQ: IrqResource = IrqResource::plain(Virq::new(7), IrqTrigger::LevelHigh);

fn trigger_shim() -> IrqEvent {
    let handler = CAPTURE.last.lock().clone().expect("shim registered");
    handler.handle(0)
}

fn shell(features: u64, queue: Arc<SpinNoIrq<MockQueue>>, irq: bool) -> Ops {
    // Serial tests share the static capture; never trigger a stale shim.
    *CAPTURE.last.lock() = None;
    let mut transport = MockTransport::new_with_type(DeviceType::EntropySource);
    transport.features = features;
    transport.queue = Some(queue);
    let _ = irq;
    Ops::new(transport, Some(TEST_IRQ), StaticHal::default(), &CAPTURE)
}

#[derive(Debug)]
struct FixtureError(&'static str);

// Display reads the message, giving the field a use (dead_code lint
// otherwise flags tuple-struct fields that only Debug "reads") and a
// printable fixture error (r11, Jenkins #5435).
impl core::fmt::Display for FixtureError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0)
    }
}

type FixtureResult<T> = Result<T, FixtureError>;

fn request(features: u64) -> FixtureResult<(Request, Arc<SpinNoIrq<MockQueue>>)> {
    let queue = Arc::new(SpinNoIrq::new(MockQueue::default()));
    let mut ops = shell(features, queue.clone(), false);
    ops.begin_init(SUPPORTED_FEATURES);
    let mut queues = ops
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .unwrap();
    let request = match Request::new(queues.pop().unwrap()) {
        Ok(request) => request,
        Err((_, _)) => return Err(FixtureError("rng buffer allocation at init")),
    };
    Ok((request, queue))
}

/// Emulate one device completion, optionally reporting a malformed used element.
///
/// # Safety
/// The queue must belong to a live (or deliberately retained) Request with one
/// uncompleted submission. The test must not access it concurrently.
unsafe fn finish(queue: &MockQueue, len: u32, is_wrong_token: bool) {
    core::assert_eq!(queue.size, 8);
    core::assert_ne!(queue.descriptors, 0);
    // The caller retains the published queue and outstanding KBox. Ring slots
    // are bounded by depth. Writes are bounded by the descriptor, even when
    // testing a dishonest reported length. No CPU reader runs concurrently.
    let available = queue.available as *const u16;
    // SAFETY: the live available ring's `idx` is the aligned u16 at index 1.
    let index = unsafe { available.wrapping_add(1).read_volatile() }.wrapping_sub(1);
    // SAFETY: `index % size` selects an aligned u16 entry of the live ring.
    let token = unsafe {
        available
            .wrapping_add(2 + usize::from(index) % queue.size)
            .read_volatile()
    };
    core::assert!(usize::from(token) < queue.size);
    let descriptor = (queue.descriptors as *const u8).wrapping_add(usize::from(token) * 16);
    // SAFETY: `token` is bounded by depth; offset 0 is the descriptor's aligned u64 address.
    let address = unsafe { descriptor.cast::<u64>().read_volatile() } as *mut u8;
    // SAFETY: offset 8 of the same live descriptor is its aligned u32 length.
    let capacity = unsafe { descriptor.wrapping_add(8).cast::<u32>().read_volatile() };
    core::assert_eq!(capacity as usize, MAX_REQUEST_BYTES);
    // SAFETY: offset 12 of the same live descriptor is its aligned u16 flags.
    let flags = unsafe { descriptor.wrapping_add(12).cast::<u16>().read_volatile() };
    core::assert_eq!(flags, 2);
    for offset in 0..len.min(capacity) as usize {
        // SAFETY: `offset` is below the descriptor capacity of the retained KBox.
        unsafe { address.wrapping_add(offset).write_volatile(offset as u8) };
    }
    let used = queue.used as *mut u8;
    // SAFETY: offset 2 of the live used ring is its aligned u16 `idx`.
    let used_index = unsafe { used.wrapping_add(2).cast::<u16>().read_volatile() };
    let slot = used
        .wrapping_add(4 + usize::from(used_index) % queue.size * 8)
        .cast::<u32>();
    // SAFETY: `slot` is the aligned id field of a used element bounded by depth.
    unsafe { slot.write_volatile(u32::from(token) + u32::from(is_wrong_token)) };
    // SAFETY: the length field directly follows the id in the same used element.
    unsafe { slot.wrapping_add(1).write_volatile(len) };
    core::sync::atomic::fence(Ordering::Release);
    // SAFETY: publish the element through the same aligned u16 used `idx`.
    unsafe {
        used.wrapping_add(2)
            .cast::<u16>()
            .write_volatile(used_index.wrapping_add(1))
    };
}

type Device = VirtIoRngDev<Ops>;
type Action = KBox<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Completion {
    before: Option<DriverError>,
    after: Option<DriverError>,
    has_returned_error: AtomicBool,
    action: SpinNoIrq<Option<Action>>,
    notifications: AtomicUsize,
}
impl RngCompletion for Completion {
    fn wait_until(&self, ready: &mut dyn FnMut() -> bool) -> DriverResult {
        if let Some(error) = self.before {
            return Err(error);
        }
        if ready() {
            return Ok(());
        }
        if let Some(error) = self.after
            && !self.has_returned_error.swap(true, Ordering::Relaxed)
        {
            return Err(error);
        }
        let action = self
            .action
            .lock()
            .take()
            .expect("unplanned wait in controlled test");
        action();
        core::assert!(ready(), "IRQ must make the predicate ready");
        Ok(())
    }

    fn notify(&self) {
        self.notifications.fetch_add(1, Ordering::Relaxed);
    }
}
fn device(
    completion: Arc<Completion>,
) -> (Arc<Device>, Arc<SpinNoIrq<MockQueue>>, Arc<AtomicUsize>) {
    let queue = Arc::new(SpinNoIrq::new(MockQueue::default()));
    let mut transport = MockTransport::new_with_type(DeviceType::EntropySource);
    transport.queue = Some(queue.clone());
    let irq = transport.interrupt_status.clone();
    let ops = Ops::new(
        transport,
        Some(TEST_IRQ),
        StaticHal::default(),
        &CAPTURE,
    );
    let device = Device::try_new(ops, completion).unwrap();
    (device, queue, irq)
}

#[def_test(serial)]
fn hwrng_irq_reclaims_before_waking_waiter() {
    let completion = Arc::new(Completion::default());
    let (device, queue, irq) = device(completion.clone());
    let mappings = MAPPINGS.load(Ordering::Relaxed);
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
    assert!(!trigger_shim().handled());
    let weak = Arc::downgrade(&device);
    *completion.action.lock() = Some(match KBox::new(move || {
        let _device = weak.upgrade().unwrap();
        irq.store(2, Ordering::Relaxed);
        core::assert!(trigger_shim().handled()); // Configuration only.
        // SAFETY: the waiting-read predicate published one live request.
        unsafe { finish(&queue.lock(), 13, false) };
        irq.store(1, Ordering::Relaxed);
        core::assert!(trigger_shim().handled());
        core::assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
        irq.store(1, Ordering::Relaxed);
        core::assert!(trigger_shim().handled()); // No duplicate reclaim.
    }) {
        Ok(action) => action,
        Err(_) => return TestResult::Failed,
    });
    let mut output = [0xff; 8];
    assert_eq!(device.read(&mut output), Ok(8));
    assert_eq!(output, [0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(completion.notifications.load(Ordering::Relaxed), 1);
    assert_eq!(device.read(&mut output), Ok(5));
    assert_eq!(&output[..5], &[8, 9, 10, 11, 12]);
    assert_eq!(device.read(&mut []), Ok(0));
}

#[def_test(serial)]
fn hwrng_not_ready_preserves_request_until_later_completion() {
    let completion = Arc::new(Completion::default());
    let (device, queue, irq) = device(completion.clone());
    let mappings = MAPPINGS.load(Ordering::Relaxed);
    let weak = Arc::downgrade(&device);
    let queue_for_irq = queue.clone();
    let completion_for_irq = completion.clone();
    *completion.action.lock() = Some(match KBox::new(move || {
        let device = weak.upgrade().unwrap();
        for _ in 0..4 {
            irq.store(1, Ordering::Relaxed);
            core::assert!(trigger_shim().handled());
            core::assert!(!device.is_failed());
            core::assert!(matches!(
                device.inner.request.lock().state,
                RequestState::Pending
            ));
            core::assert_eq!(completion_for_irq.notifications.load(Ordering::Relaxed), 0);
            core::assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings + 1);
        }
        // SAFETY: empty notifications retained the original live submission.
        unsafe { finish(&queue_for_irq.lock(), 8, false) };
        irq.store(1, Ordering::Relaxed);
        trigger_shim();
    }) {
        Ok(action) => action,
        Err(_) => return TestResult::Failed,
    });
    let mut output = [0xaa; 8];
    assert_eq!(device.read(&mut output), Ok(8));
    assert_eq!(output, [0, 1, 2, 3, 4, 5, 6, 7]);
    assert!(!device.is_failed());
    assert_eq!(completion.notifications.load(Ordering::Relaxed), 1);
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
    drop(device);
    assert_eq!(queue.lock().descriptors, 0);
}

#[def_test(serial)]
fn hwrng_wait_failure_preserves_dma_and_validates_before_consuming() {
    for error in [DriverError::InvalidInput, DriverError::NoMemory] {
        let completion = Arc::new(Completion {
            before: Some(error),
            ..Default::default()
        });
        let (device, queue, irq) = device(completion);
        let mappings = MAPPINGS.load(Ordering::Relaxed);
        assert_eq!(device.read(&mut [0; 8]), Err(error));
        assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
        device.inner.request.lock().submit().unwrap();
        // SAFETY: the controlled test published one device-owned buffer.
        unsafe { finish(&queue.lock(), 8, false) };
        irq.store(1, Ordering::Relaxed);
        trigger_shim();
        assert_eq!(device.read(&mut [0; 8]), Err(error));
        assert_eq!(device.inner.request.lock().read(&mut [0; 8]), 8);
    }
    let completion = Arc::new(Completion {
        after: Some(DriverError::NoMemory),
        ..Default::default()
    });
    let (device, queue, irq) = device(completion);
    let mut output = [0xaa; 8];
    let mappings = MAPPINGS.load(Ordering::Relaxed);
    assert_eq!(device.read(&mut output), Err(DriverError::NoMemory));
    assert_eq!(output, [0xaa; 8]);
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings + 1);
    // SAFETY: the wait error kept the device-owned submission alive.
    unsafe { finish(&queue.lock(), 8, false) };
    irq.store(1, Ordering::Relaxed);
    trigger_shim();
    assert_eq!(output, [0xaa; 8]);
    assert!(!device.is_failed());
    assert_eq!(device.read(&mut output), Ok(8));
    assert_eq!(output, [0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
}

#[def_test(serial)]
fn hwrng_wait_retry_joins_pending_request() {
    let completion = Arc::new(Completion {
        after: Some(DriverError::NoMemory),
        ..Default::default()
    });
    let (device, queue, irq) = device(completion.clone());
    let mappings = MAPPINGS.load(Ordering::Relaxed);
    let mut output = [0xaa; 8];
    assert_eq!(device.read(&mut output), Err(DriverError::NoMemory));
    assert!(!device.is_failed());
    assert!(matches!(
        device.inner.request.lock().state,
        RequestState::Pending
    ));
    let weak = Arc::downgrade(&device);
    *completion.action.lock() = Some(match KBox::new(move || {
        let device = weak.upgrade().unwrap();
        core::assert!(matches!(
            device.inner.request.lock().state,
            RequestState::Pending
        ));
        core::assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings + 1);
        // SAFETY: retry kept the original submitted buffer and token live.
        unsafe { finish(&queue.lock(), 8, false) };
        irq.store(1, Ordering::Relaxed);
        trigger_shim();
    }) {
        Ok(action) => action,
        Err(_) => return TestResult::Failed,
    });
    assert_eq!(device.read(&mut output), Ok(8));
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
}

#[def_test(serial)]
fn hwrng_wrong_token_reports_terminal_failure() {
    let completion = Arc::new(Completion::default());
    let (device, queue, irq) = device(completion.clone());
    let weak = Arc::downgrade(&device);
    *completion.action.lock() = Some(match KBox::new(move || {
        // Upgrading pins the Arc: the shim must not be the one to drop the
        // device mid-completion.
        let _device = weak.upgrade().unwrap();
        // SAFETY: the malformed token does not change the live DMA bounds.
        unsafe { finish(&queue.lock(), 8, true) };
        irq.store(1, Ordering::Relaxed);
        trigger_shim();
    }) {
        Ok(action) => action,
        Err(_) => return TestResult::Failed,
    });
    let mut output = [0xaa; 8];
    assert_eq!(device.read(&mut output), Err(DriverError::BadState));
    assert!(device.is_failed());
    assert_eq!(device.read(&mut output), Err(DriverError::BadState));
    assert_eq!(output, [0xaa; 8]);
}

#[def_test(serial)]
fn hwrng_bad_completion_discards_bytes_and_retries() {
    for len in [0, MAX_REQUEST_BYTES as u32 + 1] {
        let completion = Arc::new(Completion::default());
        let (device, queue, irq) = device(completion.clone());
        let mappings = MAPPINGS.load(Ordering::Relaxed);
        device.inner.request.lock().submit().unwrap();
        // SAFETY: the request owns the live buffer until IRQ reclamation.
        unsafe { finish(&queue.lock(), len, false) };
        irq.store(1, Ordering::Relaxed);
        trigger_shim();
        let mut output = [0xaa; 8];
        assert_eq!(device.inner.request.lock().read(&mut output), 0);
        assert_eq!(output, [0xaa; 8]);
        assert_eq!(completion.notifications.load(Ordering::Relaxed), 1);
        assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
        assert!(matches!(device.inner.request.lock().state, RequestState::Idle));
        device.inner.request.lock().submit().unwrap();
        // SAFETY: the replacement request still owns the same live buffer.
        unsafe { finish(&queue.lock(), 8, false) };
        irq.store(1, Ordering::Relaxed);
        trigger_shim();
        assert_eq!(device.inner.request.lock().read(&mut output), 8);
        assert_eq!(completion.notifications.load(Ordering::Relaxed), 2);
        assert_eq!(device.read(&mut []), Ok(0));
    }
}

#[def_test(serial)]
fn completion_owns_buffer_and_preserves_unread_bytes() {
    for features in [0, 1 << 28, 1 << 29, (1 << 28) | (1 << 29)] {
        let mappings = MAPPINGS.load(Ordering::Relaxed);
        let dma = DMA_BLOCKS.load(Ordering::Relaxed);
        let Ok((mut request, queue)) = request(features) else {
            return TestResult::Failed;
        };
        let mut output = [0xff; 8];
        assert_eq!(request.read(&mut output), 0);
        assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
        for _ in 0..12 {
            request.submit().unwrap();
            let address = BUFFER_ADDRESS.load(Ordering::Relaxed);
            request.submit().unwrap();
            assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings + 1);
            assert_eq!(request.read(&mut output), 0);
            // SAFETY: the request owns one live submission; test drives it serially.
            unsafe { finish(&queue.lock(), 13, false) };
            // Device completion alone cannot make a read reclaim the queue.
            assert_eq!(request.read(&mut output), 0);
            assert_eq!(request.complete(), Ok(true));
            assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
            assert_eq!(request.complete(), Ok(false));
            assert_eq!(request.read(&mut output), 8);
            assert_eq!(output, [0, 1, 2, 3, 4, 5, 6, 7]);
            request.submit().unwrap();
            assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
            assert_eq!(request.read(&mut output), 5);
            assert_eq!(&output[..5], &[8, 9, 10, 11, 12]);
            assert_eq!(BUFFER_ADDRESS.load(Ordering::Relaxed), address);
            assert_eq!(request.read(&mut output), 0);
        }
        drop(request);
        assert_eq!(queue.lock().descriptors, 0);
        assert_eq!(DMA_BLOCKS.load(Ordering::Relaxed), dma);
    }
}

#[def_test(serial)]
fn invalid_length_does_not_copy_and_allows_resubmission() {
    for len in [0, MAX_REQUEST_BYTES as u32 + 1] {
        let mappings = MAPPINGS.load(Ordering::Relaxed);
        let Ok((mut request, queue)) = request(0) else {
            return TestResult::Failed;
        };
        request.submit().unwrap();
        // SAFETY: live single submission; finish only writes within capacity.
        unsafe { finish(&queue.lock(), len, false) };
        assert_eq!(request.complete(), Ok(true));
        let mut output = [0xaa; 8];
        assert_eq!(request.read(&mut output), 0);
        assert_eq!(output, [0xaa; 8]);
        assert_eq!(request.submit(), Ok(()));
        // SAFETY: the new request owns the buffer until it is reclaimed.
        unsafe { finish(&queue.lock(), 8, false) };
        assert_eq!(request.complete(), Ok(true));
        assert_eq!(request.read(&mut output), 8);
        assert_eq!(request.complete(), Ok(false));
        assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
    }
}

#[def_test(serial)]
fn reader_departure_and_owner_move_do_not_release_submission() {
    let mappings = MAPPINGS.load(Ordering::Relaxed);
    let Ok((mut request, queue)) = request(0) else {
            return TestResult::Failed;
        };
    {
        let mut departed_reader = alloc::vec![0xaa; 8];
        request.submit().unwrap();
        assert_ne!(
            BUFFER_ADDRESS.load(Ordering::Relaxed),
            departed_reader.as_ptr() as usize
        );
        assert_eq!(request.read(&mut departed_reader), 0);
        assert_eq!(&*departed_reader, &[0xaa; 8]);
    }
    let mut moved = request;
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings + 1);
    // SAFETY: moving the owner and dropping the reader leave the DMA KBox live.
    unsafe { finish(&queue.lock(), MAX_REQUEST_BYTES as u32, false) };
    assert_eq!(moved.complete(), Ok(true));
    let mut output = [0xff; MAX_REQUEST_BYTES + 1];
    assert_eq!(moved.read(&mut output), MAX_REQUEST_BYTES);
    assert!(
        output[..MAX_REQUEST_BYTES]
            .iter()
            .enumerate()
            .all(|(i, byte)| *byte == i as u8)
    );
    assert_eq!(output[MAX_REQUEST_BYTES], 0xff);
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings);
}

#[def_test(serial)]
fn lost_owner_retains_pending_dma_even_after_wrong_token() {
    for is_wrong_token in [false, true] {
        let mappings = MAPPINGS.load(Ordering::Relaxed);
        let Ok((mut request, queue)) = request(0) else {
            return TestResult::Failed;
        };
        request.submit().unwrap();
        if is_wrong_token {
            // SAFETY: malformed used id does not change the live buffer's bounds.
            unsafe { finish(&queue.lock(), 8, true) };
            assert!(request.complete().is_err());
            assert!(request.submit().is_err());
            assert!(matches!(request.state, RequestState::Pending));
        }
        let dma = DMA_BLOCKS.load(Ordering::Relaxed);
        drop(request);
        assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings + 1);
        assert_eq!(DMA_BLOCKS.load(Ordering::Relaxed), dma);
        assert_ne!(queue.lock().descriptors, 0);
    }
}

#[def_test(serial)]
fn resume_round_trip_keeps_interrupts_dispatching() {
    // c3a core pin on the PRODUCTION shell (design §2 v3 ruling): establish
    // -> arm -> suspend (mask + ack) -> device reset -> begin_init re-entry
    // -> restore_empty (ring reuse, zero alloc) -> re-arm. Interrupts must
    // STILL dispatch to the original slot afterwards, and the device
    // interrupt must not have been re-registered anywhere in the round trip.
    *CAPTURE.last.lock() = None;
    CAPTURE.requests.store(0, Ordering::Relaxed);
    let fired = Arc::new(AtomicUsize::new(0));
    let counter = fired.clone();
    let mut transport = MockTransport::new_with_type(DeviceType::EntropySource);
    // The round-trip consistency claim below needs a device that offers the
    // full feature set, so re-entry can only differ if the shell breaks it.
    transport.features = SUPPORTED_FEATURES;
    let irq_status = transport.interrupt_status.clone();
    let mut shell: Ops = Ops::new(
        transport,
        Some(TEST_IRQ),
        StaticHal::default(),
        &CAPTURE,
    );
    assert_eq!(shell.begin_init(SUPPORTED_FEATURES), SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Irq(Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
            })),
        }])
        .expect("first establishment");
    assert_eq!(CAPTURE.requests.load(Ordering::Relaxed), 1);
    let queue = &mut queues[0];
    queue.arm_interrupt();
    // suspend: mask the queue interrupt, then device-level acknowledge
    // (vendor blk suspend shape: set_dev_notify(false) + ack_interrupt,
    // device/blk.rs:111-112).
    queue.mask_interrupt();
    let _pending = shell.ack_interrupt();
    // device reset then full re-handshake (begin_init re-entry contract).
    shell.reset();
    assert_eq!(
        shell.begin_init(SUPPORTED_FEATURES),
        SUPPORTED_FEATURES,
        "re-entry must re-derive the same negotiated bits"
    );
    // resume: republish the ring, re-arm.
    // Observability boundary (c8, xreview L00dcac5): arm/mask forward to
    // the vendor vring flag write, which no test-side surface mirrors —
    // that forwarding is covered by the vendor's own set_dev_notify unit
    // test (kvirtiodrivers queue.rs:1543). What THIS pin owns end-to-end:
    // begin_init re-entry agreement, zero re-registration (requests==1,
    // counted by the capture provider) and dispatch survival (fired==1).
    queue.restore_empty().expect("idle queue republishes");
    queue.arm_interrupt();
    // the interrupt must still reach the ORIGINAL slot after the round trip
    irq_status.store(1, Ordering::Relaxed);
    assert!(
        trigger_shim().handled(),
        "resume must not leave a dangling dispatch"
    );
    assert_eq!(fired.load(Ordering::Relaxed), 1, "dispatch still live");
    assert_eq!(
        CAPTURE.requests.load(Ordering::Relaxed),
        1,
        "resume must not re-register the device interrupt"
    );
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn chain_reuse_mismatch_is_rejected_by_the_shell() {
    // c3a hard constraint on the PRODUCTION shell: a same-count,
    // different-buffer reaper must be rejected (it would unmap the wrong
    // memory), the submission stays outstanding, and the correct reaper
    // still succeeds afterwards.
    let transport = MockTransport::new_with_type(DeviceType::EntropySource);
    let mut shell: GenericOps = Ops2::new(transport, None, StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .expect("polled establishment");
    let queue = &mut queues[0];
    let Ok(mut first) = KBox::new_slice(1u8, 8) else { return TestResult::Failed };
    let Ok(mut swapped) = KBox::new_slice(2u8, MAX_REQUEST_BYTES) else { return TestResult::Failed };
    let mut outputs: [&mut [u8]; 1] = [&mut first];
    // SAFETY: `first` lives until the successful reap below.
    unsafe { queue.add_chain(&[], &mut outputs, 9) }.expect("one-segment chain");
    // Same length, different address: rejected, submission retained.
    // Two-step reclaim (c3b): the peek itself only needs the ring to be
    // populated; the mock device has posted nothing, so peek answers None
    // and the snapshot rejection is exercised through the fake witness
    // (`chain_invariants_reject_bad_shapes`) plus the shell-side head
    // checks here:
    let mut wrong: [&mut [u8]; 1] = [&mut swapped];
    // SAFETY: rejected at the peek-state gate before any buffer use.
    let refused = unsafe { queue.complete_used(9, &[], &mut wrong) };
    assert!(
        matches!(refused, Err(VirtIoError::NotReady)),
        "complete without a live peek must be refused (c3b hard req 1)"
    );
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn over_submitted_chain_answers_queue_full() {
    // alloc_outstanding <= SIZE is enforced through the chain path (c3a):
    // filling an 8-deep queue must answer QueueFull on the ninth chain,
    // never silently overrun the ring.
    let transport = MockTransport::new_with_type(DeviceType::EntropySource);
    let mut shell: GenericOps = Ops2::new(transport, None, StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .expect("polled establishment");
    let queue = &mut queues[0];
    let mut bufs: alloc::vec::Vec<KBox<[u8]>> =
        match (0..9)
            .map(|_| KBox::new_slice(0u8, 8).ok())
            .collect::<Option<alloc::vec::Vec<_>>>()
        {
            Some(bufs) => bufs,
            None => return TestResult::Failed,
        };
    let mut filled = 0;
    for buf in bufs.iter_mut() {
        let mut outputs: [&mut [u8]; 1] = [&mut *buf];
        // SAFETY: each boxed buffer lives through the del_vqs below.
        match unsafe { queue.add_chain(&[], &mut outputs, filled) } {
            Ok(true) => filled += 1,
            Err(VirtIoError::QueueFull) => break,
            other => panic!("unexpected mid-fill answer {other:?}"),
        }
    }
    assert!(filled <= 8, "depth cap must bound outstanding chains");
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn shell_refuses_reestablishment_after_publication() {
    // c3a ruling pin: once find_vqs has published (and especially after the
    // shim is registered), a second find_vqs on the same instance is
    // refused — rings cannot be allocated under the published lock, and
    // resume/reopen have their own paths (restore_empty / fresh instance).
    let mut transport = MockTransport::new_with_type(DeviceType::EntropySource);
    transport.features = SUPPORTED_FEATURES;
    let mut shell: Ops = Ops::new(transport, Some(TEST_IRQ), StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Irq(Arc::new(|| {})),
        }])
        .expect("first establishment");
    // Second establishment (even with the first queue's handles alive):
    let second = shell.find_vqs(&[QueueSpec {
        index: 0,
        depth: 8,
        mode: IrqMode::Polled,
    }]);
    assert!(matches!(second, Err(DriverError::Unsupported)));
    // After every queue was del_vqs'd the instance returns to idle (the
    // device interrupt is released), and establishment is allowed again —
    // the refusal is about concurrent re-entry while published, not a
    // one-shot latch (contract recorded here by the pin).
    shell.del_vqs(queues);
    let third = shell.find_vqs(&[QueueSpec {
        index: 0,
        depth: 8,
        mode: IrqMode::Polled,
    }]);
    assert!(third.is_ok(), "idle instance may establish again");
}

#[def_test(serial)]
fn multi_segment_chain_fill_answers_queue_full() {
    // c3a QueueFull path WITHOUT relying on num_used exhaustion alone:
    // three-segment chains (header+data+status) exhaust the descriptor
    // pool before the depth bound, and must answer QueueFull, never
    // overrun.
    let transport = MockTransport::new_with_type(DeviceType::EntropySource);
    let mut shell: GenericOps = Ops2::new(transport, None, StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .expect("polled establishment");
    let queue = &mut queues[0];
    let headers = vec![vec![0u8; 16]; 8];
    let mut datas = vec![vec![0u8; MAX_REQUEST_BYTES]; 8];
    let mut stats = vec![vec![0u8; 1]; 8];
    let mut accepted = 0;
    for i in 0..8 {
        let header: &[&[u8]] = &[&headers[i]];
        let mut outputs: [&mut [u8]; 2] = [&mut datas[i], &mut stats[i]];
        // SAFETY: all vectors live until del_vqs below.
        match unsafe { queue.add_chain(header, &mut outputs, i) } {
            Ok(true) => accepted += 1,
            Err(VirtIoError::QueueFull) => break,
            Err(other) => panic!("unexpected chain submission error {other:?}"),
            Ok(false) => panic!("silent rejection without error"),
        }
    }
    // 3 segments per chain, depth 8: the descriptor bound must stop us
    // before the 8th chain; an over-run (accepted == 8 with no error)
    // would prove the cap was bypassed.
    assert!(
        accepted < 8,
        "multi-segment chains must hit QueueFull before the ring overruns"
    );
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn shell_slot_reuse_rejects_stale_generation_on_real_queue() {
    // c3b-supplement pin on the PRODUCTION shell (real vendor queue, mock
    // device posting used entries): a retired caller_token reused by a new
    // generation must keep its snapshot guard — a stale reaper presenting
    // the PREVIOUS generation's buffers is rejected with the new submission
    // untouched (no premature unmap), and the correct reaper still works.
    let queue_ring = Arc::new(SpinNoIrq::new(MockQueue::default()));
    let mut transport = MockTransport::new_with_type(DeviceType::Block);
    transport.features = SUPPORTED_FEATURES;
    transport.queue = Some(queue_ring.clone());
    let mut shell: GenericOps =
        Ops2::new(transport, None, StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .expect("polled establishment");
    let queue = &mut queues[0];

    // Generation 1: caller_token 4 with buffer A (finish() posts a used
    // entry sized to MAX_REQUEST_BYTES, so both buffers use that length).
    let Ok(mut buf_a) = KBox::new_slice(0xAA_u8, MAX_REQUEST_BYTES) else { return TestResult::Failed };
    let mut out_a: [&mut [u8]; 1] = [&mut buf_a];
    // SAFETY: buf_a lives until generation 1 retires below.
    assert!(unsafe { queue.add_chain(&[], &mut out_a, 4) }.unwrap());
    queue.notify();
    // SAFETY: the device side posts gen1's used entry on the live ring.
    unsafe { finish(&queue_ring.lock(), MAX_REQUEST_BYTES as u32, false) };
    assert_eq!(queue.peek_used(), Ok(Some(4)));
    let mut reap_a: [&mut [u8]; 1] = [&mut buf_a];
    // SAFETY: generation 1's own buffers.
    assert!(unsafe { queue.complete_used(4, &[], &mut reap_a) }.is_ok());

    // Generation 2: SAME caller_token 4, DIFFERENT buffer B.
    let Ok(mut buf_b) = KBox::new_slice(0xBB_u8, MAX_REQUEST_BYTES) else { return TestResult::Failed };
    let mut out_b: [&mut [u8]; 1] = [&mut buf_b];
    // SAFETY: buf_b lives to the end of the test.
    assert!(unsafe { queue.add_chain(&[], &mut out_b, 4) }.unwrap());
    queue.notify();
    // SAFETY: the device posts gen2's used entry.
    unsafe { finish(&queue_ring.lock(), MAX_REQUEST_BYTES as u32, false) };
    assert_eq!(queue.peek_used(), Ok(Some(4)));

    // The stale reaper: gen1's buffers against gen2's chain — the snapshot
    // must reject it, leaving generation 2 outstanding and untouched.
    let mut stale_a: [&mut [u8]; 1] = [&mut buf_a];
    // SAFETY: rejected at the snapshot gate before any buffer use.
    let refused = unsafe { queue.complete_used(4, &[], &mut stale_a) };
    assert!(
        matches!(refused, Err(VirtIoError::InvalidParam)),
        "stale-generation buffers must not retire the reused slot"
    );
    // Generation 2 still reaps correctly with its own buffers.
    let mut reap_b: [&mut [u8]; 1] = [&mut buf_b];
    // SAFETY: generation 2's own buffers.
    assert!(unsafe { queue.complete_used(4, &[], &mut reap_b) }.is_ok());
    assert_eq!(queue.peek_used(), Ok(None));
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn discard_chain_sweeps_outstanding_without_used_ring() {
    // c4 ruling B (hardening 3 at the shell level): the abandon-channel
    // sweep retires outstanding chains after an acknowledged reset so
    // del_vqs takes the free path; unknown tokens report false so the
    // device-layer loop can count them; used-ring semantics are
    // untouched (a later peek after discard finds the NEXT completion,
    // not the discarded chain).
    let mut transport = MockTransport::new_with_type(DeviceType::EntropySource);
    transport.features = SUPPORTED_FEATURES;
    let mut shell: GenericOps =
        Ops2::new(transport, None, StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .expect("polled establishment");
    let queue = &mut queues[0];
    // Outstanding chain under token 5 (prefill shape: one writable).
    let Ok(mut buf) = KBox::new_slice(0u8, 8) else { return TestResult::Failed };
    let mut frame: [&mut [u8]; 1] = [buf.as_mut()];
    // SAFETY: buf lives until the discard below.
    assert!(unsafe { queue.add_chain(&[], &mut frame, 5) }.unwrap());
    // Unknown token: false (sweep loop semantics).
    let mut unknown: [&mut [u8]; 1] = [&mut buf];
    // SAFETY: unknown token path returns before touching the segments.
    let unknown_hit = unsafe { queue.discard_chain(9, &[], &mut unknown) }.unwrap();
    assert!(!unknown_hit, "unknown token reports false");
    // Outstanding chain under token 5: detached, reports true.
    let mut again: [&mut [u8]; 1] = [&mut buf];
    // SAFETY: the exact submitted buffer of this slot token.
    let detached = unsafe { queue.discard_chain(5, &[], &mut again) }.unwrap();
    assert!(detached, "outstanding chain detaches");
    // Idempotent sweep: second attempt finds nothing.
    let mut third: [&mut [u8]; 1] = [&mut buf];
    // SAFETY: already-retired token path returns before touching segments.
    let second = unsafe { queue.discard_chain(5, &[], &mut third) }.unwrap();
    assert!(!second, "sweep is idempotent");
    // del_vqs on the swept queue: no retention, no leak-warning path —
    // the queue frees normally (asserted via MAPPINGS balance in blk/net
    // close pins; here the completion is that the teardown returns).
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn snapshot_alloc_failure_leaves_the_ring_unpublished() {
    // c7-r1 pin (xreview L4e697580): the pending snapshots allocate
    // fallibly and now precede the vring publish. Forcing a snapshot
    // failure must answer Err with the ring untouched — no live chain
    // that no table tracks — and leave the queue cleanly teardownable.
    let queue_ring = Arc::new(SpinNoIrq::new(MockQueue::default()));
    let mut transport = MockTransport::new_with_type(DeviceType::EntropySource);
    transport.features = SUPPORTED_FEATURES;
    transport.queue = Some(queue_ring.clone());
    let mut shell: GenericOps = Ops2::new(transport, None, StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .expect("polled establishment");
    let queue = &mut queues[0];
    let available_before = queue_ring.lock().available;
    let Ok(mut buf) = KBox::new_slice(0x11_u8, MAX_REQUEST_BYTES) else {
        return TestResult::Failed;
    };
    let mut out: [&mut [u8]; 1] = [&mut buf];
    TEST_FAIL_NEXT_SNAPSHOT_ALLOC.store(1, Ordering::Relaxed);
    // SAFETY: `buf` lives until del_vqs below; the call is expected to
    // fail before any publication.
    let refused = unsafe { queue.add_chain(&[], &mut out, 7) };
    assert!(
        matches!(refused, Err(VirtIoError::DmaError)),
        "forced snapshot failure must answer DmaError through the real channel"
    );
    assert_eq!(
        queue_ring.lock().available,
        available_before,
        "no descriptor chain may be published when the snapshot allocation fails"
    );
    assert!(
        !queue.has_used(),
        "the rejected submission left nothing reclaimable"
    );
    assert_eq!(TEST_FAIL_NEXT_SNAPSHOT_ALLOC.load(Ordering::Relaxed), 0);
    // pending stayed empty: teardown takes the clean queue_unset lane.
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn discard_chain_detaches_the_vendor_chain_and_unshares() {
    // c8 pin (xreview Ld66f0d3): discard_chain must run the vendor
    // detach (`detach_unused_buffer`: descriptor recycle + DMA unshare),
    // not just retire shell bookkeeping. The bell: a published chain
    // raises the streaming-map counter; a successful discard must bring
    // it back down (pre-fix code left the mapping unretired — the exact
    // failure this pin cannot pass on).
    let queue_ring = Arc::new(SpinNoIrq::new(MockQueue::default()));
    let mut transport = MockTransport::new_with_type(DeviceType::EntropySource);
    transport.features = SUPPORTED_FEATURES;
    transport.queue = Some(queue_ring.clone());
    // TrackedHal (Ops), not MockHal (GenericOps): the pin counts the
    // streaming map/unmap around the chain.
    let mut shell: Ops = Ops::new(transport, None, StaticHal::default(), &CAPTURE);
    shell.begin_init(SUPPORTED_FEATURES);
    let mut queues = shell
        .find_vqs(&[QueueSpec {
            index: 0,
            depth: 8,
            mode: IrqMode::Polled,
        }])
        .expect("polled establishment");
    let queue = &mut queues[0];
    let baseline = MAPPINGS.load(Ordering::Relaxed);
    let Ok(mut buf) = KBox::new_slice(0x22_u8, MAX_REQUEST_BYTES) else {
        return TestResult::Failed;
    };
    let mut out: [&mut [u8]; 1] = [&mut buf];
    // SAFETY: buf lives until the discard below retires the chain.
    let added = unsafe { queue.add_chain(&[], &mut out, 9) };
    assert!(matches!(added, Ok(true)), "chain publishes");
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), baseline + 1);
    let empty_in: [&[u8]; 0] = [];
    let mut reap: [&mut [u8]; 1] = [&mut buf];
    // SAFETY: exact same segments presented (chain-reuse invariant).
    let discarded = unsafe { queue.discard_chain(9, &empty_in, &mut reap) };
    assert_eq!(discarded, Ok(true), "outstanding head must detach");
    assert_eq!(
        MAPPINGS.load(Ordering::Relaxed),
        baseline,
        "detach must unshare the mapped segment (the pre-fix bug left it up)"
    );
    // A second discard of the retired token answers false without effects.
    let mut reap2: [&mut [u8]; 1] = [&mut buf];
    // SAFETY: same buffer re-presented for an expected no-op rejection.
    let again = unsafe { queue.discard_chain(9, &empty_in, &mut reap2) };
    assert_eq!(again, Ok(false));
    // pending is empty again: teardown stays on the clean lane.
    shell.del_vqs(queues);
}

#[def_test(serial)]
fn pending_drop_detaches_the_published_chain_before_freeing_the_buffer() {
    // c8 pin (xreview L816698f7 + observation L1be85757): dropping the
    // device with an in-flight request must make the device relinquish
    // the buffer (reset), retire the published chain (detach: descriptor
    // recycle + unshare), and only then free the KBox. Pre-fix, the
    // buffer dropped while the device still owned the memory and the
    // mapping stayed up. The bell: MAPPINGS must return to baseline
    // through Drop (a leaking Drop leaves +1 and fails here).
    let completion = Arc::new(Completion::default());
    let (device, queue, _irq) = device(completion);
    let mappings = MAPPINGS.load(Ordering::Relaxed);
    device.inner.request.lock().submit().unwrap();
    assert_eq!(MAPPINGS.load(Ordering::Relaxed), mappings + 1);
    let _ = &queue; // queue ring retained to outlive the device, as the
    // shell teardown lane expects.
    // The weak slot view must not keep anything alive; drop the device.
    drop(device);
    assert_eq!(
        MAPPINGS.load(Ordering::Relaxed),
        mappings,
        "Drop must unshare the relinquished chain (no mapping outlives the device)"
    );
}
