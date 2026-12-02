// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;

use driver_os_api::{IrqHandler, IrqHandlerToken, IrqOp, IrqResource, ResError};
use unittest::{assert, assert_eq, def_test};
use virtio_drivers::{
    StaticHal,
    transport::{DeviceStatus, DeviceType, InterruptStatus},
};
use zerocopy::{FromBytes, Immutable, IntoBytes};

use super::*;
use crate::mock_virtio::{MockHal, MockTransport};
use crate::ops_shell::OpsShell;

type P9Ops = OpsShell<MockTransport, MockHal, StaticHal<MockHal>, 16>;

/// The shell constructor still demands a provider reference; a Polled
/// device never consults it (find_vqs skips registration).
struct NoopIrq;
// SAFETY: stateless.
unsafe impl Send for NoopIrq {}
// SAFETY: stateless.
unsafe impl Sync for NoopIrq {}
impl IrqOp for NoopIrq {
    fn request_irq(
        &self,
        _irq: IrqResource,
        _handler: Arc<dyn IrqHandler>,
    ) -> Result<IrqHandlerToken, ResError> {
        Err(ResError::Unsupported)
    }
    fn release_irq(&self, _irq: IrqResource, _token: IrqHandlerToken) {}
    fn set_irq_enabled(&self, _irq: IrqResource, _enabled: bool) {}
}
static NOOP: NoopIrq = NoopIrq;

fn p9_shell(transport: MockTransport) -> P9Ops {
    // Polled by contract: no interrupt resource passed to the shell.
    P9Ops::new(transport, None, StaticHal::default(), &NOOP)
}

#[def_test]
fn test_virtio_9p_init_failure() {
    let mut transport = MockTransport::new();
    transport.device_type = DeviceType::_9P;
    // tag_len = 0 in the zeroed config space: rejected at mount-tag read,
    // and the established queue is torn down on that path.
    let dev = VirtIo9pDev::<P9Ops>::try_new(p9_shell(transport));
    assert!(dev.is_err());
}

#[def_test]
fn test_virtio_9p_mount_tag() {
    let mut transport = MockTransport::new();
    transport.device_type = DeviceType::_9P;
    let tag = b"hostshare";
    let len = tag.len() as u16;
    {
        let mut config = transport.config_space.lock();
        config[0..2].copy_from_slice(&len.to_le_bytes());
        config[2..2 + tag.len()].copy_from_slice(tag);
    }

    let dev = VirtIo9pDev::<P9Ops>::try_new(p9_shell(transport)).unwrap();
    assert_eq!(dev.name(), "virtio-9p");
    assert_eq!(dev.device_kind(), DeviceKind::Fs9p);
    assert_eq!(dev.mount_tag(), "hostshare");
}

#[def_test]
fn test_virtio_9p_concurrency_traits() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<VirtIo9pDev<P9Ops>>();
}

/// Descriptor entry (16 bytes) for reading chain addresses.
#[repr(C)]
#[derive(Clone, Copy)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

/// Immediate-completion device role for the synchronous Polled loop:
/// on notify the fake reads the avail head, writes the 9p response into
/// the chain's writable segment and posts the used entry — all inside
/// the driver's own call stack (no task needed, same shape as the net
/// QueueTransport with `is_immediate`).
struct P9ImmediateTransport {
    base: MockTransport,
    ring: Arc<kspin::SpinNoIrq<crate::mock_virtio::MockQueue>>,
}

impl P9ImmediateTransport {
    fn new_with_tag(tag: &[u8]) -> (Self, Arc<kspin::SpinNoIrq<crate::mock_virtio::MockQueue>>) {
        let mut base = MockTransport::new();
        base.device_type = DeviceType::_9P;
        // No INDIRECT: keep the chain in the main descriptor table so
        // the fake device can follow head -> next directly.
        base.features = (1 << 29) | (1 << 32) | (1 << 33);
        {
            let mut config = base.config_space.lock();
            config[0..2].copy_from_slice(&(tag.len() as u16).to_le_bytes());
            config[2..2 + tag.len()].copy_from_slice(tag);
        }
        let ring = Arc::new(kspin::SpinNoIrq::new(crate::mock_virtio::MockQueue::default()));
        (
            Self {
                base,
                ring: ring.clone(),
            },
            ring,
        )
    }
}

impl virtio_drivers::transport::Transport for P9ImmediateTransport {
    fn device_type(&self) -> DeviceType {
        DeviceType::_9P
    }
    fn read_device_features(&mut self) -> u64 {
        self.base.read_device_features()
    }
    fn write_driver_features(&mut self, features: u64) {
        self.base.write_driver_features(features);
    }
    fn max_queue_size(&mut self, queue: u16) -> u32 {
        self.base.max_queue_size(queue)
    }
    fn notify(&mut self, _queue: u16) {
        // Device role: complete the one outstanding chain right now.
        // Known boundary (c8, xreview L805525c39): in-stack completion
        // means the driver's peek-empty spin branch is never exercised
        // here — a delayed completion needs a second thread posting used
        // later, and the task machinery is outside this crate's test
        // dependency face. The pin's contract is the full request ring
        // (header==used.len) and synchronous retirement; the spin branch
        // shares its shape with the vendor add_notify_wait_pop loop it
        // replaced (equivalence argument in design §c5).
        let (descriptors, available, used, depth) = {
            let q = self.ring.lock();
            (q.descriptors, q.available, q.used, q.size)
        };
        // SAFETY: queue_set published these ring addresses and the driver
        // initialized the avail chain before notify; the device posts one
        // used entry per notify (synchronous test device emulation).
        unsafe {
            post_used(descriptors, available, used, depth);
        }
    }
    fn get_status(&self) -> DeviceStatus {
        self.base.get_status()
    }
    fn set_status(&mut self, status: DeviceStatus) {
        self.base.set_status(status);
    }
    fn set_guest_page_size(&mut self, size: u32) {
        self.base.set_guest_page_size(size);
    }
    fn requires_legacy_layout(&self) -> bool {
        self.base.requires_legacy_layout()
    }
    fn queue_set(
        &mut self,
        queue: u16,
        size: u32,
        descriptors: virtio_drivers::PhysAddr,
        driver_area: virtio_drivers::PhysAddr,
        device_area: virtio_drivers::PhysAddr,
    ) {
        let mut ring = self.ring.lock();
        ring.size = size as usize;
        ring.descriptors = descriptors as usize;
        ring.available = driver_area as usize;
        ring.used = device_area as usize;
        let _ = queue;
    }
    fn queue_unset(&mut self, _queue: u16) {
        *self.ring.lock() = crate::mock_virtio::MockQueue::default();
    }
    fn queue_used(&mut self, _queue: u16) -> bool {
        false
    }
    fn ack_interrupt(&mut self) -> InterruptStatus {
        self.base.ack_interrupt()
    }
    fn read_config_generation(&self) -> u32 {
        self.base.read_config_generation()
    }
    fn read_config_space<V: FromBytes + IntoBytes>(
        &self,
        offset: usize,
    ) -> virtio_drivers::Result<V> {
        self.base.read_config_space(offset)
    }
    fn write_config_space<V: IntoBytes + Immutable>(
        &mut self,
        offset: usize,
        value: V,
    ) -> virtio_drivers::Result<()> {
        self.base.write_config_space(offset, value)
    }
}

#[def_test]
fn test_virtio_9p_request_completes_via_polled_used_ring() {
    // The synchronous wait loop (first production Polled consumer):
    // submit -> notify (immediate device completion in-stack) -> spin
    // finds the used entry -> complete_used retires -> header size must
    // equal used.len (vendor contract, IoError otherwise).
    let (transport, _ring) = P9ImmediateTransport::new_with_tag(b"hostshare");
    let ops: OpsShell<P9ImmediateTransport, MockHal, StaticHal<MockHal>, 16> =
        OpsShell::new(transport, None, StaticHal::default(), &NOOP);
    let dev = VirtIo9pDev::<_>::try_new(ops).unwrap();
    let req = [8u8, 0, 0, 0, 19, 0, 0];
    let mut out = [0u8; 16];
    assert_eq!(dev.request(&req, &mut out), Ok(8));
    assert_eq!(&out[..8], &[8, 0, 0, 0, 8, 0, 0, 0x13]);
    drop(dev);
}

/// The fake device's completion step (one unsafe region, reviewed once):
/// read the last published avail entry, follow the two-segment chain,
/// write the 9p response into the writable segment, and post the used
/// entry {id, len=8} with the release publish order the driver expects.
#[expect(
    unsafe_op_in_unsafe_fn,
    reason = "CG-024-lint-exceptions: the test device emulation performs a \
              sequence of ring reads/writes reviewed as one unit; the caller \
              guarantees live, driver-initialized rings (queue_set recorded \
              addresses while the device is alive)"
)]
///
/// # Safety
///
/// The caller (notify) guarantees `descriptors/available/used` are the
/// live ring addresses recorded by queue_set while the device object is
/// alive, `depth` matches the published queue size, and the driver has
/// initialized the avail entry + chain descriptors before notifying.
unsafe fn post_used(descriptors: usize, available: usize, used: usize, depth: usize) {
    core::assert_ne!(descriptors, 0, "queue published before notify");
    core::assert_ne!(depth, 0);
    let avail = available as *const u16;
    // avail ring: flags u16@0, idx u16@2, ring[depth]@4 (u16 entries).
    let end = *avail.add(1);
    core::assert_ne!(end, 0, "no available chain");
    let slot = *avail.add(2 + (usize::from(end - 1) % depth));
    let desc = descriptors as *const Desc;
    let head = *desc.add(usize::from(slot));
    let second = *desc.add(usize::from(head.next));
    core::assert!(second.len >= 8);
    let payload = [8u8, 0, 0, 0, 8, 0, 0, 0x13];
    core::ptr::copy_nonoverlapping(payload.as_ptr(), second.addr as *mut u8, 8);
    // UsedRing: flags u16@0, idx u16@2, ring[0] = {id u32@4, len u32@8}.
    let used_base = used as *mut u8;
    *(used_base.add(4) as *mut u32) = u32::from(slot);
    *(used_base.add(8) as *mut u32) = 8u32;
    core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
    let idx = used_base.add(2) as *mut u16;
    let next = core::ptr::read_volatile(idx).wrapping_add(1);
    core::ptr::write_volatile(idx, next);
}
