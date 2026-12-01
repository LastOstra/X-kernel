// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! The card `/dev/dri/cardN` serves.
//!
//! Everything the vendor runtime does to this node arrives as one ioctl, so
//! the shape here is a dispatch table and the state it reaches for. The state
//! is per open file ([`OpenState`]), not per card: handles name buffers in a
//! `u32`, and a shared table would let one client's guess name another's
//! buffer.

use alloc::sync::Arc;

use dmabuf::{CpuAccess, DmaBuf, SharedDmaBuf};
use kspin::SpinNoPreempt;
use kvfs::{
    DeviceFileOps, MmapMapper, NodeFlags, VfsError, VfsFile, VfsFileBuilder, VfsInode, VfsResult,
};
use log::warn;
use memaddr::PhysAddrRange;
use posix_types::UserPtr;

use crate::{
    abi::*,
    engine::{self, EngineError, SubmitRequest},
    gem::{self, HandleTable},
};

/// The bus id reported by [`DRM_IOCTL_GET_UNIQUE`].
///
/// A string rather than an empty answer: an empty one is legal but the
/// runtime's `libdrm` shim treats "no bus id" as "not a usable device".
const UNIQUE: &str = "platform:rknpu";

/// What [`DRM_IOCTL_GET_MAGIC`] hands out. The value is opaque to the runtime;
/// it only has to look like a magic rather than an error.
const MAGIC: u32 = 1;

/// Everything one `open()` owns.
struct OpenState {
    handles: SpinNoPreempt<HandleTable>,
}

impl OpenState {
    fn new() -> Self {
        Self {
            handles: SpinNoPreempt::new(HandleTable::new()),
        }
    }
}

/// The NPU card.
///
/// Stateless on purpose: the card is a shared endpoint and all of its state is
/// either per open file or attached by [`crate::engine`]. That is also what
/// lets it exist and serve buffers before any hardware was found.
pub struct RknpuCard;

impl DeviceFileOps for RknpuCard {
    fn open(&self, _inode: &VfsInode, file: &mut VfsFileBuilder) -> VfsResult<()> {
        file.set_private_data(Arc::new(OpenState::new()));
        Ok(())
    }

    fn ioctl(&self, file: &VfsFile, _cred: &kcred::Cred, cmd: u32, arg: usize) -> VfsResult<usize> {
        let state = file
            .private_data_get::<OpenState>()
            .ok_or(VfsError::InvalidInput)?;

        match cmd {
            // Accepted and forgotten. The runtime issues them while probing;
            // a shim that has already decided to answer has nothing to track.
            DRM_IOCTL_SET_MASTER | DRM_IOCTL_DROP_MASTER => Ok(0),
            // Answered with a refusal rather than a no-op: the runtime uses
            // these to decide whether it is talking to an AGP-era device, and
            // "success" would tell it something false about this one.
            DRM_IOCTL_AGP_ACQUIRE | DRM_IOCTL_AGP_RELEASE => Err(VfsError::InvalidInput),

            DRM_IOCTL_VERSION => version(arg),
            DRM_IOCTL_GET_UNIQUE => unique(arg),
            DRM_IOCTL_SET_VERSION => set_version(arg),
            DRM_IOCTL_GET_MAGIC => get_magic(arg),
            DRM_IOCTL_GEM_FLINK => gem_flink(arg),
            DRM_IOCTL_PRIME_HANDLE_TO_FD => prime_handle_to_fd(&state, arg),
            DRM_IOCTL_PRIME_FD_TO_HANDLE => prime_fd_to_handle(&state, arg),

            DRM_IOCTL_RKNPU_ACTION => action(arg),
            DRM_IOCTL_RKNPU_MEM_CREATE => mem_create(&state, arg),
            DRM_IOCTL_RKNPU_MEM_MAP => mem_map(&state, arg),
            DRM_IOCTL_RKNPU_MEM_DESTROY => mem_destroy(&state, arg),
            DRM_IOCTL_RKNPU_MEM_SYNC => mem_sync(&state, arg),
            DRM_IOCTL_RKNPU_SUBMIT => submit(&state, arg),

            // The request table was recovered from the runtime binary and is a
            // lower bound: anything else it turns out to send lands here, and
            // this line is how we find out what it was.
            other => {
                warn!(
                    "rknpu: unknown ioctl {other:#010x} (type {:#04x}, nr {:#04x}, size {})",
                    (other >> 8) & 0xff,
                    other & 0xff,
                    (other >> 16) & 0x3fff,
                );
                Err(VfsError::InvalidInput)
            }
        }
    }

    fn mmap(&self, file: &VfsFile, mapper: &mut dyn MmapMapper) -> VfsResult<()> {
        let state = file
            .private_data_get::<OpenState>()
            .ok_or(VfsError::InvalidInput)?;
        let offset = mapper.offset() as u64;
        let buf = state
            .handles
            .lock()
            .resolve_offset(offset)
            .ok_or(VfsError::InvalidInput)?;
        map_buffer(&buf, mapper)
    }

    fn flags(&self) -> NodeFlags {
        NodeFlags::NON_CACHEABLE
    }
}

/// Maps `buf`'s whole allocation into the caller's address space.
///
/// The range is the *allocation*, not the requested length: an `mmap` length
/// is page-granular, and a buffer smaller than a page would otherwise round
/// down to nothing. The range is absolute — `map_physical` maps exactly what
/// it is given — and the buffer is resolved from the fd offset before this
/// call, so no offset is applied twice.
///
/// The buffer rides along as the mapping's keep-alive, so the allocation
/// outlives whichever of the handle and the mapping goes first.
fn map_buffer(buf: &SharedDmaBuf, mapper: &mut dyn MmapMapper) -> VfsResult<()> {
    /// Keeps one export alive for as long as the VMA exists.
    ///
    /// The mapper's owner is type-erased, and a trait object cannot be upcast
    /// to `Any`, so the shared export rides inside this concrete wrapper.
    struct MappingOwner {
        /// Held only so the export outlives the VMA; never read.
        _buf: SharedDmaBuf,
    }

    let window = buf.window();
    let range = PhysAddrRange::from_start_size(window.phys_start, window.len_bytes);
    let keep_alive: Arc<dyn core::any::Any + Send + Sync> =
        Arc::new(MappingOwner { _buf: buf.clone() });
    mapper.map_physical_owned(range, keep_alive)
}

// ---------------------------------------------------------------------------
// DRM core
// ---------------------------------------------------------------------------

/// Fills one `(len, ptr)` pair of a two-phase string reply.
///
/// Linux's `drm_copy_field`: the reported length is `strlen(value)` without
/// the NUL, the copy is truncated to the caller's capacity, and a short buffer
/// is not an error. The query phase — a null pointer — is where the caller
/// learns how much to allocate.
fn write_string(len: &mut usize, ptr: u64, text: &str, is_partial_copy: bool) -> VfsResult<()> {
    let needed = text.len();
    if ptr == 0 {
        *len = needed;
        return Ok(());
    }
    let capacity = *len;
    // `drm_copy_field` (VERSION) truncates to the caller's capacity;
    // `drm_getunique` copies only when the buffer holds the whole string.
    let copy = if is_partial_copy {
        capacity.min(needed)
    } else if capacity >= needed {
        needed
    } else {
        0
    };
    if copy > 0 {
        let dst = UserPtr::<u8>::from(ptr as usize);
        dst.write_vm_slice(&text.as_bytes()[..copy])
            .map_err(|_| VfsError::BadAddress)?;
    }
    *len = needed;
    Ok(())
}

fn version(arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<DrmVersion>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;
    req.version_major = DRIVER_VERSION_MAJOR;
    req.version_minor = DRIVER_VERSION_MINOR;
    req.version_patchlevel = 0;
    write_string(&mut req.name_len, req.name, DRIVER_NAME, true)?;
    write_string(&mut req.date_len, req.date, DRIVER_DATE, true)?;
    write_string(&mut req.desc_len, req.desc, DRIVER_DESC, true)?;
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

fn unique(arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<DrmUnique>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;
    write_string(&mut req.unique_len, req.unique, UNIQUE, false)?;
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

fn set_version(arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<DrmSetVersion>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;

    // Linux drm_setversion: major -1 is a query; otherwise the requested
    // interface must be major 1 and minor 0..=DRM_IF_MINOR. It always reports
    // the interface it supports (1.4), not the caller's request.
    let requested_major = req.drm_di_major;
    let requested_minor = req.drm_di_minor;
    if requested_major != -1
        && (requested_major != DRM_IF_MAJOR || !(0..=DRM_IF_MINOR).contains(&requested_minor))
    {
        return Err(VfsError::InvalidInput);
    }

    req.drm_di_major = DRM_IF_MAJOR;
    req.drm_di_minor = DRM_IF_MINOR;
    req.drm_dd_major = DRIVER_VERSION_MAJOR;
    req.drm_dd_minor = DRIVER_VERSION_MINOR;
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

fn get_magic(arg: usize) -> VfsResult<usize> {
    UserPtr::<u32>::from(arg)
        .write_vm(MAGIC)
        .map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

fn gem_flink(arg: usize) -> VfsResult<usize> {
    // Refused, and the read is kept so that an unreadable pointer is reported
    // as one rather than as "unsupported".
    let dst = UserPtr::<DrmGemFlink>::from(arg);
    let _req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;
    // A GEM name is a namespace shared across processes, and there is no
    // second process to name this buffer for. Handing back the handle and
    // calling it a name would be a name that means nothing to anyone else; a
    // caller that trusted it would be wrong later rather than now.
    Err(VfsError::InvalidInput)
}

/// Exports a handle as a new dma-buf fd.
///
/// # Execution context
///
/// Requires a process-thread context: it reads `current_cred()` and installs
/// the fd in `current_files()`. It may sleep while allocating the descriptor
/// and growing the file table, so it must not be called from IRQ/softirq
/// context or while holding a spinlock.
fn prime_handle_to_fd(state: &OpenState, arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<DrmPrimeHandle>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;
    // Linux's drm_prime_handle_to_fd_ioctl accepts exactly these two bits and
    // passes DRM_CLOEXEC to get_unused_fd_flags(); an unknown bit is EINVAL.
    if req.flags & !(DRM_CLOEXEC | DRM_RDWR) != 0 {
        return Err(VfsError::InvalidInput);
    }
    let buf = state
        .handles
        .lock()
        .lookup(req.handle)
        .ok_or(VfsError::InvalidInput)?;

    let file = dmabuf::new_file(buf, kprocess::current_cred())?;
    let fd = kprocess::current_files().add_file(file, req.flags & DRM_CLOEXEC != 0)?;

    req.fd = fd;
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

/// Imports a dma-buf fd as a handle.
///
/// # Execution context
///
/// Requires a process-thread context: it resolves the fd through
/// `current_files()`. It may allocate a handle-table entry, so it must not be
/// called from IRQ/softirq context or while holding a spinlock.
fn prime_fd_to_handle(state: &OpenState, arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<DrmPrimeHandle>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;

    let file = kprocess::current_files().get_file(req.fd)?;
    let buf = dmabuf::lookup(&file).ok_or(VfsError::InvalidInput)?;
    let id = state.handles.lock().insert_imported(&buf)?;

    req.handle = id;
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

// ---------------------------------------------------------------------------
// The six NPU requests
// ---------------------------------------------------------------------------

fn action(arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<RknpuAction>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;

    req.value = match req.flags {
        // The silicon's identity, reported as the silicon reports it — or as
        // the part is known to answer when no engine is attached, since a
        // runtime that cannot read this gives up before it asks anything else.
        RKNPU_GET_HW_VERSION => engine::engine().map_or(FIRE_MAGIC, |e| e.hw_version()),
        RKNPU_GET_DRV_VERSION => RKNPU_DRV_VERSION,
        // Zero, and the runtime branches on it: non-zero sends it down an
        // IOMMU path this port does not implement.
        RKNPU_GET_IOMMU_EN => 0,
        // No on-chip SRAM is granted. The runtime treats a shortfall as
        // ordinary and falls back to main memory.
        RKNPU_GET_TOTAL_SRAM_SIZE | RKNPU_GET_FREE_SRAM_SIZE => 0,
        RKNPU_POWER_ON | RKNPU_POWER_OFF => 0,
        RKNPU_GET_FREQ | RKNPU_SET_FREQ | RKNPU_ACT_RESET => {
            warn!("rknpu: action {} is not implemented; answered 0", req.flags);
            0
        }
        other => {
            // Answered rather than refused, and logged: the action table is a
            // lower bound recovered from the binary, so this line is how the
            // remaining entries announce themselves.
            warn!("rknpu: unknown action {other}; answered 0");
            0
        }
    };

    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

fn mem_create(state: &OpenState, arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<RknpuMemCreate>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;

    // Refused, not downgraded. A buffer the device cannot address as one run
    // is not a slower buffer, it is an answer the runtime would act on and be
    // wrong about — and it only asks because we said there is no IOMMU to
    // scatter through.
    if req.flags & (RKNPU_MEM_NON_CONTIGUOUS | RKNPU_MEM_IOMMU) != 0 {
        warn!(
            "rknpu: mem_create flags {:#x} need scatter or an IOMMU; refused",
            req.flags
        );
        return Err(VfsError::InvalidInput);
    }

    let size_bytes = usize::try_from(req.size).map_err(|_| VfsError::InvalidInput)?;
    // Allocation may wait for DMA mapping/TLB work, so it runs outside the
    // per-file handle-table lock; the table is taken only to name it.
    let heap = gem::create(size_bytes)?;
    let named = state.handles.lock().insert_heap(&heap)?;

    req.handle = named.id;
    req.obj_addr = named.id as u64;
    req.dma_addr = named.heap.bus_addr();
    // Linux reports the page-aligned allocation size, not the request.
    req.size = named.heap.window().len_bytes as u64;
    req.sram_size = 0;
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

fn mem_map(state: &OpenState, arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<RknpuMemMap>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;
    if state.handles.lock().lookup(req.handle).is_none() {
        return Err(VfsError::InvalidInput);
    }
    req.offset = HandleTable::offset_of(req.handle);
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}

fn mem_destroy(state: &OpenState, arg: usize) -> VfsResult<usize> {
    // Read for its side effect on the caller: a token that names nothing is
    // still "destroyed", because the ABI has no way to report otherwise and a
    // double free is not an error the runtime can act on.
    let dst = UserPtr::<RknpuMemDestroy>::from(arg);
    let req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;
    // Drop the object after the table lock is released: releasing a heap
    // export may wait for DMA mapping/TLB work.
    let removed = state.handles.lock().destroy(req.handle);
    drop(removed);
    Ok(0)
}

fn mem_sync(state: &OpenState, arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<RknpuMemSync>::from(arg);
    let req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;
    let id = u32::try_from(req.obj_addr).map_err(|_| VfsError::InvalidInput)?;
    let buf = state
        .handles
        .lock()
        .lookup(id)
        .ok_or(VfsError::InvalidInput)?;

    // Linux runs each requested direction independently: TO_DEVICE cleans the
    // CPU's writes out, FROM_DEVICE invalidates what the device wrote. Both
    // can be set, and neither means "nothing to do".
    let to_device = req.flags & RKNPU_MEM_SYNC_TO_DEVICE != 0;
    let from_device = req.flags & RKNPU_MEM_SYNC_FROM_DEVICE != 0;
    gem::sync(&buf, req.offset, req.size, to_device, from_device)?;
    Ok(0)
}

fn submit(state: &OpenState, arg: usize) -> VfsResult<usize> {
    let dst = UserPtr::<RknpuSubmit>::from(arg);
    let mut req = dst.read_vm().map_err(|_| VfsError::BadAddress)?;

    // No NPU was found, or it has gone away. Refused rather than accepted and
    // dropped: a runtime told its job ran will read back a stale output buffer
    // and believe it.
    let engine = engine::engine().ok_or_else(|| {
        warn!("rknpu: submit with no engine attached");
        VfsError::NoSuchDevice
    })?;

    // A caller that named no tasks, or named a buffer this file does not hold,
    // has a bug on its own side; answering "no device" would send it looking
    // in the wrong place. The rest of the request's validity is the engine's
    // to judge — it is the side that knows what the hardware can run.
    if req.task_number == 0 {
        return Err(VfsError::InvalidInput);
    }
    let task_id = u32::try_from(req.task_obj_addr).map_err(|_| VfsError::InvalidInput)?;
    // Take the task buffer and the file's complete object snapshot under the
    // same table lock. The snapshot is held across the blocking submission, so
    // a concurrent MEM_DESTROY can remove a command buffer from the table but
    // cannot free it while the core may still read it.
    let (tasks, objects) = {
        let table = state.handles.lock();
        let tasks = table.lookup_heap(task_id).ok_or(VfsError::InvalidInput)?;
        let objects = table.snapshot();
        (tasks, objects)
    };

    // The task descriptors are the device's, not the CPU's, and they are
    // allocated cacheable: whatever the caller wrote has to reach memory
    // before a core reads it. Cleaned here rather than left to the caller's
    // own sync — a stale descriptor is a job that runs against the previous
    // iteration's registers, which is a wrong answer, not a slow one. The
    // whole buffer, because nothing here knows where inside it the
    // descriptors are.
    tasks.end_cpu_access(CpuAccess::Write)?;

    // The buffer is user-mapped as well, so `tasks` is passed as a raw address
    // rather than a shared slice; the `Arc` keeps the allocation alive for the
    // whole blocking call, and the engine uses unaligned volatile reads for
    // descriptors, which is how a DMA buffer must be treated.
    let tasks_ptr = tasks.as_ptr();
    let tasks_len = tasks.window().len_bytes;

    let result = engine.submit(SubmitRequest {
        tasks: tasks_ptr,
        tasks_len,
        params: &req,
    });
    let done = match result {
        Ok(done) => {
            // The hardware has finished; the snapshot's extra references can
            // go now.
            drop(objects);
            done
        }
        Err(err) => {
            return match err {
                EngineError::Invalid => Err(VfsError::InvalidInput),
                // Nothing was programmed: the engine rejected this request
                // before prepare_jobs/commit. Its buffers were never exposed
                // to the hardware, so quarantining them would only leak.
                EngineError::Wedged => Err(VfsError::Io),
                // The core may still be running: masking its line does not
                // stop DMA, and this port has no CRU reset. Keep the snapshot
                // alive until the device is rebound instead of freeing memory
                // the hardware may still read.
                EngineError::Status | EngineError::Timeout => {
                    gem::quarantine(objects);
                    Err(VfsError::Io)
                }
            };
        }
    };

    // Written back only now: `task_counter` reports how many tasks ran, and
    // saying so before the hardware has run them would be a claim, not a
    // report. `hw_elapse_time` is the engine's commit-to-completion time, as
    // Linux reports it.
    req.task_counter = done.task_counter;
    req.hw_elapse_time = done.hw_elapse_time_ns;
    dst.write_vm(req).map_err(|_| VfsError::BadAddress)?;
    Ok(0)
}
