// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Task-owned virtio block activation, publication and drained removal.
//!
//! The block device runs on the transport seam (M3 cut 3b): the shell
//! establishes the queue and owns the single device interrupt (D2 — this
//! module no longer calls `request_irq`; the retired `block_irq` helper's
//! acknowledgement duty moved into the shell's Q3 ISR shim). The hard-IRQ
//! completion signal reaches the deferred reclaimer through a weak wake
//! slot installed after construction (same handoff shape as the rng
//! knife), so the shim callback never keeps the device alive by itself.

use alloc::sync::{Arc, Weak};
#[cfg(unittest)]
use core::sync::atomic::{AtomicBool, Ordering};

use block::{Gendisk, GendiskRef, completion::BlockCompletionOperations};
use driver_base::{Device, DriverError, DriverResult};
use driver_os_api::{DmaInfo, IrqResource};
use kdevice::ProbeContext;
use kspin::SpinNoIrq;
use virtio::{Transport, VirtIoBlkDev, ops::VirtioDeviceOps};

use super::{
    device_ops::{BLK_QUEUE_SIZE, dma_backend_from_view},
    glue::VirtIoHalImpl,
};
use crate::{block_completion, block_completion_dispatch::BlockIoReclaimer};

/// Close operations needed after the transport type is erased.
pub(super) trait BlockActivationOps: Send + Sync {
    fn suspend(&self) -> DriverResult<()>;
    fn resume(&self) -> DriverResult<()>;
    fn begin_close(&self, notification: Arc<dyn block::completion::BlockSignals>);
    fn disable_interrupts(&self);
    fn finish_close(&self);
}

impl<D: VirtioDeviceOps + Sync + 'static> BlockActivationOps for VirtIoBlkDev<D> {
    fn suspend(&self) -> DriverResult<()> {
        VirtIoBlkDev::suspend(self)
    }

    fn resume(&self) -> DriverResult<()> {
        VirtIoBlkDev::resume(self)
    }

    fn begin_close(&self, notification: Arc<dyn block::completion::BlockSignals>) {
        VirtIoBlkDev::begin_close(self, notification)
    }

    fn disable_interrupts(&self) {
        VirtIoBlkDev::disable_interrupts(self)
    }

    fn finish_close(&self) {
        VirtIoBlkDev::finish_close(self)
    }
}

pub(super) struct BlockActivation {
    pub(super) device: Arc<dyn BlockActivationOps>,
    reclaimer: Arc<BlockIoReclaimer>,
    disk: Option<GendiskRef>,
    closed: bool,
}

impl BlockActivation {
    pub(super) fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        // Prepare on the removing task, not the original probe task. No
        // recoverable failure may let device-core continue tearing down live DMA.
        #[expect(
            clippy::expect_used,
            reason = "CG-021-no-panic-on-reachable-failure: Device removal runs in sleepable task \
                      context; each newly created completion has a fresh ID and four inline \
                      waiter slots"
        )]
        let mut drain = block_completion::prepare_block_wait().expect("block close task context");
        #[expect(
            clippy::expect_used,
            reason = "CG-021-no-panic-on-reachable-failure: Device removal runs in sleepable task \
                      context; each newly created completion has a fresh ID and four inline \
                      waiter slots"
        )]
        let mut stop = block_completion::prepare_block_wait().expect("block close task context");
        self.device.begin_close(drain.signals());
        if let Some(disk) = &self.disk {
            block::del_gendisk(disk.device_number());
        }
        drain.wait_completion();
        self.device.disable_interrupts();
        // The device interrupt itself retires with the shell inside
        // finish_close (del_vqs releases the last dispatch slot, design §4
        // remove ordering) — there is no separate DevIrq handle here.
        self.reclaimer.stop_and_wait(stop.as_mut());
        self.device.finish_close();
    }
}

impl Drop for BlockActivation {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(unittest)]
static FAIL_NEXT_DISK_ALLOC: AtomicBool = AtomicBool::new(false);

#[cfg(unittest)]
pub(super) fn fail_next_disk_alloc() {
    FAIL_NEXT_DISK_ALLOC.store(true, Ordering::Release);
}

#[cfg(unittest)]
fn take_disk_alloc_failure() -> bool {
    FAIL_NEXT_DISK_ALLOC.swap(false, Ordering::AcqRel)
}

/// Weak wake slot: the shim's hard-IRQ callback marks the reclaimer
/// pending through it; installed right after construction (the shell
/// registers the interrupt inside `find_vqs`, before the reclaimer
/// exists, hence the slot handoff — same shape as the rng knife).
type WakeSlot = Arc<SpinNoIrq<Option<Weak<BlockIoReclaimer>>>>;

/// One shell monomorph: build the depth-`SIZE` OpsShell over the
/// transport, attach the wake-slot IRQ signal and run the shared
/// type-erased activation tail (the rng knife's shape).
fn activate_shell<T, B, const SIZE: usize>(
    ctx: &ProbeContext<'_>,
    transport: T,
    irq: IrqResource,
    backend: B,
) -> DriverResult<BlockActivation>
where
    T: Transport + Send + 'static,
    B: virtio::DmaBackend + Clone + Send + Sync + 'static,
{
    let provider = crate::resource::resource_provider();
    let wake: WakeSlot = Arc::new(SpinNoIrq::new(None));
    let signal_wake = wake.clone();
    let ops = virtio::ops_shell::OpsShell::<T, VirtIoHalImpl, B, SIZE>::new(
        transport,
        Some(irq),
        backend,
        provider,
    );
    let device = Arc::new(VirtIoBlkDev::try_new_irq(
        ops,
        Arc::new(move || {
            if let Some(reclaimer) = signal_wake.lock().as_ref().and_then(Weak::upgrade) {
                reclaimer.mark_pending();
            }
        }),
    )?);
    activate_device(ctx, device, wake)
}

pub(super) fn activate<T: Transport + Send + 'static>(
    ctx: &ProbeContext<'_>,
    mut transport: T,
    irq: Option<IrqResource>,
    dma_view: Option<DmaInfo>,
) -> DriverResult<BlockActivation> {
    let irq = irq.ok_or(DriverError::InvalidInput)?;
    // Device-advertised ring depth, the way Linux virtblk sizes its tag
    // set from the established vring (virtqueue_get_vring_size). The
    // vendor ring is a const parameter, so the advertised value selects
    // the largest supported depth at or below it; at or under the floor
    // the historical depth 16 stays (including the vendor's strict
    // rejection of devices smaller than 16).
    let advertised = transport.max_queue_size(0);
    // Each backend is its own monomorph (distinct DMA backends); both
    // flow into the same type-erased activation tail.
    if let Ok(backend) = dma_backend_from_view(dma_view) {
        if advertised >= BLK_QUEUE_SIZE as u32 {
            activate_shell::<_, _, { BLK_QUEUE_SIZE }>(ctx, transport, irq, backend)
        } else if advertised >= 128 {
            activate_shell::<_, _, 128>(ctx, transport, irq, backend)
        } else if advertised >= 64 {
            activate_shell::<_, _, 64>(ctx, transport, irq, backend)
        } else {
            activate_shell::<_, _, 16>(ctx, transport, irq, backend)
        }
    } else {
        // No firmware DMA view (today: the PCI path, whose description is
        // out of scope until the M4 confluence): the legacy static HAL
        // keeps the historical behavior (same fallback the rng knife
        // documents; equivalence-pinned by the activation tests).
        if advertised >= BLK_QUEUE_SIZE as u32 {
            activate_shell::<_, _, { BLK_QUEUE_SIZE }>(
                ctx,
                transport,
                irq,
                virtio::StaticHal::<VirtIoHalImpl>::default(),
            )
        } else if advertised >= 128 {
            activate_shell::<_, _, 128>(
                ctx,
                transport,
                irq,
                virtio::StaticHal::<VirtIoHalImpl>::default(),
            )
        } else if advertised >= 64 {
            activate_shell::<_, _, 64>(
                ctx,
                transport,
                irq,
                virtio::StaticHal::<VirtIoHalImpl>::default(),
            )
        } else {
            activate_shell::<_, _, 16>(
                ctx,
                transport,
                irq,
                virtio::StaticHal::<VirtIoHalImpl>::default(),
            )
        }
    }
}

fn activate_device<D: VirtioDeviceOps + Sync + 'static>(
    ctx: &ProbeContext<'_>,
    device: Arc<VirtIoBlkDev<D>>,
    wake: WakeSlot,
) -> DriverResult<BlockActivation> {
    let completion: Arc<dyn BlockCompletionOperations> = device.clone();
    let reclaimer = BlockIoReclaimer::new(Arc::downgrade(&completion));
    // Install the wake target BEFORE enabling delivery: from this point the
    // shim callback (registered at find_vqs) can reach the reclaimer.
    *wake.lock() = Some(Arc::downgrade(&reclaimer));
    let close_device: Arc<dyn BlockActivationOps> = device.clone();
    let mut activation = BlockActivation {
        device: close_device,
        reclaimer,
        disk: None,
        closed: false,
    };
    #[cfg(unittest)]
    if take_disk_alloc_failure() {
        return Err(DriverError::NoMemory);
    }
    let disk = Gendisk::alloc_mq(
        device.name().into(),
        virtio::VIRTIO_BLK_MAJOR,
        device.index() << virtio::VIRTIO_BLK_PART_BITS,
        1 << virtio::VIRTIO_BLK_PART_BITS,
        device.clone(),
    )?;
    activation.disk = Some(disk.clone());
    device.enable_interrupts();
    kclass::publish_block(ctx, disk)?;
    Ok(activation)
}

unittest::path_mod_test!(
    virtio_block_activation_unittest,
    "../../../ut-tests/virtio_block_activation_unittest.rs"
);
