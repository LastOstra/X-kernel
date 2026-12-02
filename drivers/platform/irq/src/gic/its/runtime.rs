// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Boot-lifetime owner of the ITS table/queue capability layer.

use arm_gic_driver::v3::{Its, ItsCommand, VirtAddr as ItsVirtAddr};
use kspin::{NoOp, SpinLock};
use lazyinit::LazyInit;

use super::{
    ItsBoot,
    queue::{COMMAND_QUEUE_BYTES, CommandQueue, QueueError},
    tables::{ItsTablePolicy, ItsTableSizing, ItsTables, TableError},
};

static ITS_RUNTIME: LazyInit<ItsRuntime> = LazyInit::new();
/// Retains failed table allocations so live ITS/GICR BASERs never point at
/// freed pages after a partially successful boot.
static RETIRED_TABLES: LazyInit<ItsTables> = LazyInit::new();

/// Failure while constructing the ITS runtime capability layer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimeError {
    /// Sizing or allocation failed.
    Table(TableError),
    /// The command ring could not be constructed.
    Queue(QueueError),
    /// No redistributor count is available for pending-table sizing.
    MissingRedistributorCount,
}

struct ItsRuntime {
    tables: ItsTables,
    queue: SpinLock<NoOp, CommandQueue<'static, Its>>,
    sync_target: u64,
}

/// Builds the six contiguous tables, programs/verifies the ITS and GICR BASERs,
/// and constructs the command queue over the command-table `PageRef`.
///
/// No command is sent, no devid is claimed and no flow is enabled. Failure
/// leaves the B2b domain registered but publishes no runtime.
pub(super) fn init(boot: ItsBoot) -> Result<(), RuntimeError> {
    let capabilities = boot.capabilities;
    let cpus = super::super::gicv3::redistributor_count()
        .ok_or(RuntimeError::MissingRedistributorCount)?;
    let sizing = ItsTableSizing::from_caps(
        capabilities.device_id_bits,
        capabilities.event_id_bits,
        usize::from(capabilities.itt_entry_size),
        usize::from(capabilities.device_entry_size),
        usize::from(capabilities.collection_entry_size),
        capabilities.collections,
        ItsTablePolicy {
            max_devices: 256,
            max_vectors: 2,
            cpus,
        },
    )
    .map_err(RuntimeError::Table)?;
    let mut tables = ItsTables::allocate(sizing).map_err(RuntimeError::Table)?;

    // SAFETY: `probe` already mapped this exact ITS frame for the kernel
    // lifetime and `boot.descriptor.base` is its physical base. The runtime
    // retains the `PageRef`s and the `Its` for the kernel lifetime as well.
    let mut its = unsafe { Its::new(ItsVirtAddr::new(boot.virt_base), boot.descriptor.base) };
    if let Err(error) = tables.program_its(&mut its) {
        retire(tables);
        return Err(RuntimeError::Table(error));
    }
    if let Err(error) = tables.program_lpi() {
        retire(tables);
        return Err(RuntimeError::Table(error));
    }
    its.init_command_queue(tables.command_phys() as u64, COMMAND_QUEUE_BYTES);
    its.enable();

    // SAFETY: `tables.command_phys()` is an exact, zeroed contiguous command
    // PageRef retained by `runtime`; `p2v` is the direct map for that physical
    // range. The slice is exclusively owned by this command queue for the
    // runtime's kernel lifetime.
    let ring = unsafe {
        core::slice::from_raw_parts_mut(
            kaddr_layout::p2v(tables.command_phys()) as *mut u8,
            COMMAND_QUEUE_BYTES,
        )
    };
    let sync_target = its.phys_base();
    let mut queue = match CommandQueue::new(its, ring) {
        Ok(queue) => queue,
        Err(error) => {
            retire(tables);
            return Err(RuntimeError::Queue(error));
        }
    };
    queue.reset_cursor();
    if let Err(error) = queue.submit(&[ItsCommand::sync(sync_target)]) {
        retire(tables);
        return Err(RuntimeError::Queue(error));
    }
    let status = queue.status();
    let runtime = ItsRuntime {
        tables,
        queue: SpinLock::new(queue),
        sync_target,
    };
    // Read the guarded field in a separate statement so the lock guard is
    // dropped before console I/O (CG-013).
    let queue_faulted = runtime.queue.lock().is_faulted();
    khal::kprintln!(
        "ITS: runtime tables ready command={:#x} device={:#x} collection={:#x} itt={:#x} \
         queue_faulted={}",
        runtime.tables.command_phys(),
        runtime.tables.device_phys(),
        runtime.tables.collection_phys(),
        runtime.tables.itt_phys(),
        queue_faulted,
    );
    khal::kprintln!("ITS: sync target={:#x}", runtime.sync_target);
    khal::kprintln!(
        "ITS: queue status write={} write_abs={} read={} epoch={} read_abs={} creadr={:#x} ring={}",
        status.0,
        status.1,
        status.2,
        status.3,
        status.4,
        status.5,
        status.6
    );
    khal::kprintln!(
        "ITS: runtime table total={} bytes",
        runtime.tables.sizing().total_bytes().unwrap_or(0)
    );
    ITS_RUNTIME.init_once(runtime);
    Ok(())
}

fn retire(tables: ItsTables) {
    let _ = RETIRED_TABLES.init_once(tables);
    khal::kprintln!("ITS: runtime failed; table pages retained for live BASERs");
}

#[cfg(unittest)]
pub(super) fn registered() -> bool {
    ITS_RUNTIME.get().is_some()
}

#[cfg(unittest)]
pub(super) fn qemu_mapc(icid: u16, target: u64) -> Result<(), QueueError> {
    // SAFETY: guest unittest execution is single-threaded for this fixture and
    // this runtime is immutable after boot. No production path calls this.
    let runtime = ITS_RUNTIME.get().ok_or(QueueError::Faulted)?;
    runtime.queue.lock().submit(&[
        ItsCommand::mapc(icid, target, true),
        ItsCommand::sync(runtime.sync_target),
    ])
}

#[cfg(unittest)]
pub(super) fn qemu_mapd(devid: u32, event_count: u32) -> Result<usize, QueueError> {
    // SAFETY: as above: test-only single-threaded access to the boot runtime.
    let runtime = ITS_RUNTIME.get().ok_or(QueueError::Faulted)?;
    let itt_phys = runtime
        .tables
        .itt_device_phys(devid as usize)
        .ok_or(QueueError::InvalidRing)?;
    runtime.queue.lock().submit(&[
        ItsCommand::mapd(devid, itt_phys as u64, event_count, true),
        ItsCommand::sync(runtime.sync_target),
    ])?;
    Ok(itt_phys)
}

#[cfg(unittest)]
pub(super) fn qemu_device_entry(devid: u32) -> Option<u64> {
    let runtime = ITS_RUNTIME.get()?;
    let phys = runtime.tables.device_entry_phys(devid as usize)?;
    let virt = kaddr_layout::p2v(phys);
    // The ITS writes the device table through the interconnect; drop this
    // CPU's stale zero-line copy before reading the entry.
    karch::invalidate_dcache_range_to_poc(memaddr::VirtAddr::from_usize(virt), 8);
    // SAFETY: the device-table PageRef is retained by the runtime and the
    // direct map is read-only here; the entry lies within its allocation.
    Some(unsafe { core::ptr::read_volatile(virt as *const u64) })
}

#[cfg(unittest)]
pub(super) fn qemu_creadr() -> Option<u64> {
    ITS_RUNTIME
        .get()
        .map(|runtime| runtime.queue.lock().creadr())
}

#[cfg(unittest)]
pub(super) fn qemu_itt_phys(devid: u32) -> Option<usize> {
    ITS_RUNTIME.get()?.tables.itt_device_phys(devid as usize)
}
