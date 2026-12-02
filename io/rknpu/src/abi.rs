// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! The DRM-shaped userspace ABI that the vendor NPU runtime speaks.
//!
//! `librknnrt.so` is a closed binary and this module exists to satisfy it
//! verbatim: it opens `/dev/dri/cardN`, checks the driver name through
//! `DRM_IOCTL_VERSION` to decide whether the node is an NPU, and then issues a
//! small DRM core subset plus six requests of its own. No `/proc/dri` tree is
//! involved. Nothing here is designed — the numbers were recovered by
//! disassembling the runtime, and the struct sizes cross-check them, because
//! `_IOC` folds `sizeof` into the request code.
//!
//! That is the reason every type below carries a size and offset assertion
//! rather than a comment: a struct that drifts by one field does not misalign
//! an argument, it **changes the ioctl number**, and the dispatcher falls
//! through to its default arm. The build fails instead.

/// Builds a Linux `_IOC` request code.
///
/// This is the same encoding the `dmabuf` and `drmdevice` UAPI modules use;
/// the copies exist because no shared `_IOC` helper is exported by the tree
/// yet. Extracting one is deliberate follow-up work, kept out of this change.
const fn ioc(dir: u32, ty: u32, nr: u32, size: u32) -> u32 {
    (dir << 30) | (ty << 8) | nr | (size << 16)
}

const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

/// `'d'` — the DRM ioctl type byte, and the base the six NPU requests hang off.
const DRM_IOCTL_BASE: u32 = b'd' as u32;

/// Where a driver's private requests start in the DRM numbering.
const DRM_COMMAND_BASE: u32 = 0x40;

/// `_IOWR(DRM_IOCTL_BASE, nr, T)`.
const fn drm_iowr<T>(nr: u32) -> u32 {
    ioc(
        IOC_READ | IOC_WRITE,
        DRM_IOCTL_BASE,
        nr,
        core::mem::size_of::<T>() as u32,
    )
}

/// `_IOR(DRM_IOCTL_BASE, nr, T)`.
const fn drm_ior<T>(nr: u32) -> u32 {
    ioc(
        IOC_READ,
        DRM_IOCTL_BASE,
        nr,
        core::mem::size_of::<T>() as u32,
    )
}

/// `_IO(DRM_IOCTL_BASE, nr)`.
const fn drm_io(nr: u32) -> u32 {
    ioc(0, DRM_IOCTL_BASE, nr, 0)
}

// ---------------------------------------------------------------------------
// DRM core, the subset the runtime uses
// ---------------------------------------------------------------------------

/// `struct drm_version` — reported by [`DRM_IOCTL_VERSION`].
///
/// Two-phase: the runtime passes null pointers first to learn the lengths, then
/// calls again with buffers. The query phase is the load-bearing one — a
/// caller that is told zero there hands a null buffer to `strstr`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DrmVersion {
    pub version_major: i32,
    pub version_minor: i32,
    pub version_patchlevel: i32,
    /// The four bytes the C compiler inserts to align `name_len`.
    ///
    /// Spelled out rather than left implicit: this struct crosses the
    /// copy-to-user boundary, and a type with implicit padding cannot honor
    /// the [`UserWrite`](posix_types::UserWrite) contract — a round trip would
    /// publish whatever the kernel's stack happened to hold in those bytes.
    pub _pad: u32,
    pub name_len: usize,
    pub name: u64,
    pub date_len: usize,
    pub date: u64,
    pub desc_len: usize,
    pub desc: u64,
}

/// `struct drm_unique` — the bus identifier string, same two-phase shape.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DrmUnique {
    pub unique_len: usize,
    pub unique: u64,
}

/// `struct drm_set_version` — interface-version negotiation.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DrmSetVersion {
    /// [in] The interface version the caller wants.
    pub drm_di_major: i32,
    pub drm_di_minor: i32,
    /// [out] The driver version, which is what the caller settles for.
    pub drm_dd_major: i32,
    pub drm_dd_minor: i32,
}

/// `struct drm_gem_flink` — turn a handle into a global name.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DrmGemFlink {
    /// [in] Local handle.
    pub handle: u32,
    /// [out] Global name.
    pub name: u32,
}

/// `struct drm_prime_handle` — exchange a handle for a dma-buf fd, or back.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DrmPrimeHandle {
    /// [in/out] Local handle.
    pub handle: u32,
    /// [in] `DRM_CLOEXEC` and/or `DRM_RDWR`.
    pub flags: u32,
    /// [out] for handle-to-fd, [in] for fd-to-handle.
    pub fd: i32,
}

pub const DRM_IOCTL_VERSION: u32 = drm_iowr::<DrmVersion>(0x00);
pub const DRM_IOCTL_GET_UNIQUE: u32 = drm_iowr::<DrmUnique>(0x01);
pub const DRM_IOCTL_GET_MAGIC: u32 = drm_ior::<u32>(0x02);
pub const DRM_IOCTL_SET_VERSION: u32 = drm_iowr::<DrmSetVersion>(0x07);
pub const DRM_IOCTL_GEM_FLINK: u32 = drm_iowr::<DrmGemFlink>(0x0a);
pub const DRM_IOCTL_SET_MASTER: u32 = drm_io(0x1e);
pub const DRM_IOCTL_DROP_MASTER: u32 = drm_io(0x1f);
/// AGP-era requests. The runtime sends them while probing and reads the
/// refusal as "this is not an AGP device", so they are answered with an error
/// rather than a no-op.
pub const DRM_IOCTL_AGP_ACQUIRE: u32 = drm_io(0x30);
pub const DRM_IOCTL_AGP_RELEASE: u32 = drm_io(0x31);
pub const DRM_IOCTL_PRIME_HANDLE_TO_FD: u32 = drm_iowr::<DrmPrimeHandle>(0x2d);
pub const DRM_IOCTL_PRIME_FD_TO_HANDLE: u32 = drm_iowr::<DrmPrimeHandle>(0x2e);

/// `DRM_CLOEXEC`: install the exported descriptor close-on-exec.
pub const DRM_CLOEXEC: u32 = 0o2000000;
/// `DRM_RDWR`: export the buffer with read/write access.
pub const DRM_RDWR: u32 = 2;

/// The DRM interface major version this card implements.
pub const DRM_IF_MAJOR: i32 = 1;
/// The highest DRM interface minor version this card implements.
pub const DRM_IF_MINOR: i32 = 4;

// ---------------------------------------------------------------------------
// The six requests the NPU driver owns
// ---------------------------------------------------------------------------

/// One core's share of a submission.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RknpuSubcoreTask {
    pub task_start: u32,
    pub task_number: u32,
}

/// `struct rknpu_submit` — one blocking job.
///
/// `task_obj_addr` names the dma-buf holding the packed hardware task
/// descriptors; `task_counter` is written back with how many ran.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RknpuSubmit {
    pub flags: u32,
    #[expect(
        clippy::allow_attributes,
        reason = "CG-024-lint-exceptions: Dylint lint is unknown to ordinary Clippy"
    )]
    #[allow(
        unknown_lints,
        unitless_time_integer,
        reason = "CG-011-time-unit-names: Linux UAPI field `struct rknpu_submit.timeout` from \
                  drivers/rknpu/include/rknpu_ioctl.h"
    )]
    pub timeout: u32,
    pub task_start: u32,
    pub task_number: u32,
    /// [out] Tasks the driver accepted.
    pub task_counter: u32,
    pub priority: i32,
    /// Device address of the task-descriptor buffer.
    ///
    /// Starts at offset 24: `priority` ends there, so there is no implicit
    /// padding between them.
    pub task_obj_addr: u64,
    pub iommu_domain_id: u32,
    pub reserved: u32,
    pub task_base_addr: u64,
    /// [out] Hardware elapsed time.
    pub hw_elapse_time: i64,
    /// Which cores to use; see [`RKNPU_CORE_AUTO_MASK`] and friends.
    pub core_mask: u32,
    /// Accepted and ignored: the runtime has no fence to give us.
    pub fence_fd: i32,
    /// Per-core slice, indexed by core for one or two cores and offset by two
    /// for three: RK3588's three-core layout places the per-core slices at
    /// `[2..4]`, while one- and two-core jobs use `[0..1]`.
    pub subcore_task: [RknpuSubcoreTask; 5],
}

/// `struct rknpu_mem_create` — allocate a buffer the runtime can map.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RknpuMemCreate {
    /// [out] Handle.
    pub handle: u32,
    /// [in] See [`RKNPU_MEM_NON_CONTIGUOUS`] and friends.
    pub flags: u32,
    /// [in] Requested length.
    pub size: u64,
    /// [out] Opaque object token, not a device address.
    pub obj_addr: u64,
    /// [out] The address the device sees.
    pub dma_addr: u64,
    /// [out] On-chip SRAM granted; we grant none.
    pub sram_size: u64,
    pub iommu_domain_id: i32,
    pub core_mask: u32,
}

/// `struct rknpu_mem_map` — obtain the mmap offset for a handle.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RknpuMemMap {
    /// [in] Handle.
    pub handle: u32,
    pub reserved: u32,
    /// [out] Synthetic offset; page-aligned because userspace `mmap` refuses
    /// anything else before the request reaches the kernel.
    pub offset: u64,
}

/// `struct rknpu_mem_destroy` — release a handle.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RknpuMemDestroy {
    /// [in] Handle.
    pub handle: u32,
    pub reserved: u32,
    /// [in] The object token from [`RknpuMemCreate`].
    pub obj_addr: u64,
}

/// `struct rknpu_mem_sync` — explicit cache maintenance for a range.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RknpuMemSync {
    /// [in] See [`RKNPU_MEM_SYNC_TO_DEVICE`].
    pub flags: u32,
    pub reserved: u32,
    /// [in] The object token from [`RknpuMemCreate`].
    pub obj_addr: u64,
    /// [in] Offset into the object.
    pub offset: u64,
    /// [in] Length.
    pub size: u64,
}

/// `struct rknpu_action` — capability and power queries.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RknpuAction {
    /// [in] Which action; see [`RKNPU_GET_HW_VERSION`] and friends.
    pub flags: u32,
    /// [out] The answer, except for [`RKNPU_SET_FREQ`].
    pub value: u32,
}

pub const DRM_IOCTL_RKNPU_ACTION: u32 = drm_iowr::<RknpuAction>(DRM_COMMAND_BASE);
pub const DRM_IOCTL_RKNPU_SUBMIT: u32 = drm_iowr::<RknpuSubmit>(DRM_COMMAND_BASE + 0x01);
pub const DRM_IOCTL_RKNPU_MEM_CREATE: u32 = drm_iowr::<RknpuMemCreate>(DRM_COMMAND_BASE + 0x02);
pub const DRM_IOCTL_RKNPU_MEM_MAP: u32 = drm_iowr::<RknpuMemMap>(DRM_COMMAND_BASE + 0x03);
pub const DRM_IOCTL_RKNPU_MEM_DESTROY: u32 = drm_iowr::<RknpuMemDestroy>(DRM_COMMAND_BASE + 0x04);
pub const DRM_IOCTL_RKNPU_MEM_SYNC: u32 = drm_iowr::<RknpuMemSync>(DRM_COMMAND_BASE + 0x05);

// ---------------------------------------------------------------------------
// Values carried inside those structs
// ---------------------------------------------------------------------------

/// Cores an RK3588 NPU has.
pub const MAX_CORES: usize = 3;

/// The timeout a submission gets when the caller asks for none.
///
/// Not zero: the ABI's timeout field is a request, and a job with no deadline
/// at all would hold the calling task forever if a core wedged.
pub const DEFAULT_TIMEOUT_MS: u32 = 1000;

/// Let the driver pick the cores. It picks exactly one, which is what the
/// runtime gets when it does not ask for more.
pub const RKNPU_CORE_AUTO_MASK: u32 = 0x00;
pub const RKNPU_CORE0_MASK: u32 = 0x01;
pub const RKNPU_CORE1_MASK: u32 = 0x02;
pub const RKNPU_CORE2_MASK: u32 = 0x04;

/// `rknpu_action.flags`.
pub const RKNPU_GET_HW_VERSION: u32 = 0;
pub const RKNPU_GET_DRV_VERSION: u32 = 1;
pub const RKNPU_GET_FREQ: u32 = 2;
pub const RKNPU_SET_FREQ: u32 = 3;
pub const RKNPU_ACT_RESET: u32 = 6;
/// Answered `0`: the runtime picks its memory strategy from this, and there is
/// no IOMMU in front of the NPU.
pub const RKNPU_GET_IOMMU_EN: u32 = 18;
pub const RKNPU_POWER_ON: u32 = 20;
pub const RKNPU_POWER_OFF: u32 = 21;
pub const RKNPU_GET_TOTAL_SRAM_SIZE: u32 = 22;
pub const RKNPU_GET_FREE_SRAM_SIZE: u32 = 23;

/// `rknpu_submit.flags`.
pub const RKNPU_JOB_BLOCK: u32 = 0 << 1;
pub const RKNPU_JOB_PINGPONG: u32 = 1 << 2;

/// `rknpu_mem_create.flags`.
///
/// [`RKNPU_MEM_NON_CONTIGUOUS`] is refused rather than silently downgraded: a
/// buffer the device cannot address as one run is not a slower buffer, it is a
/// wrong answer.
pub const RKNPU_MEM_NON_CONTIGUOUS: u32 = 1 << 0;
pub const RKNPU_MEM_CACHEABLE: u32 = 1 << 1;
pub const RKNPU_MEM_IOMMU: u32 = 1 << 4;
pub const RKNPU_MEM_ZEROING: u32 = 1 << 5;

/// `rknpu_mem_sync.flags`.
pub const RKNPU_MEM_SYNC_TO_DEVICE: u32 = 1 << 0;
pub const RKNPU_MEM_SYNC_FROM_DEVICE: u32 = 1 << 1;

/// What a live RK3588 NPU core reports in its identification register:
/// `"FIRE"` little-endian.
pub const FIRE_MAGIC: u32 = 0x4649_5245;

/// The version string the runtime matches on. `/proc/dri/N/name` must start
/// with `rknpu` or the node is not recognised as an NPU at all.
pub const DRIVER_NAME: &str = "rknpu";
pub const DRIVER_DATE: &str = "20260101";
pub const DRIVER_DESC: &str = "Avatar OS RK3588 NPU (DRM-compat shim)";
pub const DRIVER_VERSION_MAJOR: i32 = 1;
pub const DRIVER_VERSION_MINOR: i32 = 0;

/// The version the runtime asks for and the one reported as the driver's.
/// `1000000` is what a working vendor driver answers.
pub const RKNPU_DRV_VERSION: u32 = 1_000_000;

// ---------------------------------------------------------------------------
// Layout: the sizes are part of every request code
// ---------------------------------------------------------------------------

// A struct that drifts here does not misalign an argument — it renames the
// ioctl. These assertions are the only thing standing between a refactor and a
// silent fall-through to the default arm.
const _: () = assert!(core::mem::size_of::<DrmVersion>() == 64);
const _: () = assert!(core::mem::size_of::<DrmUnique>() == 16);
const _: () = assert!(core::mem::size_of::<DrmSetVersion>() == 16);
const _: () = assert!(core::mem::size_of::<DrmGemFlink>() == 8);
const _: () = assert!(core::mem::size_of::<DrmPrimeHandle>() == 12);
const _: () = assert!(core::mem::size_of::<RknpuSubcoreTask>() == 8);
const _: () = assert!(core::mem::size_of::<RknpuSubmit>() == 104);
const _: () = assert!(core::mem::size_of::<RknpuMemCreate>() == 48);
const _: () = assert!(core::mem::size_of::<RknpuMemMap>() == 16);
const _: () = assert!(core::mem::size_of::<RknpuMemDestroy>() == 16);
const _: () = assert!(core::mem::size_of::<RknpuMemSync>() == 32);
const _: () = assert!(core::mem::size_of::<RknpuAction>() == 8);

// `RknpuSubmit` is the one struct whose fields are not naturally packed: the
// alignment of `task_obj_addr` forces four bytes of padding after `priority`,
// and dropping that padding is an easy mistake to make when reordering fields.
// `priority` ends at 24, exactly where the u64 begins: there is no implicit
// padding in `RknpuSubmit`, so the `UserRead`/`UserWrite` no-padding contract
// in `impl_user_copy!` holds for it. These assertions make that a compile-time
// fact rather than a reading of the struct.
const _: () = assert!(core::mem::offset_of!(RknpuSubmit, priority) == 20);
const _: () = assert!(core::mem::offset_of!(RknpuSubmit, task_obj_addr) == 24);
const _: () = assert!(core::mem::offset_of!(RknpuSubmit, task_base_addr) == 40);
const _: () = assert!(core::mem::offset_of!(RknpuSubmit, subcore_task) == 64);
const _: () = assert!(core::mem::size_of::<RknpuSubmit>() == 104);
const _: () = assert!(core::mem::offset_of!(RknpuMemCreate, obj_addr) == 16);
const _: () = assert!(core::mem::offset_of!(DrmVersion, name_len) == 16);
// `DrmVersion` is the only struct here whose C layout has implicit padding;
// the field that models it has to sit exactly where the compiler would put it,
// or the struct grows and every request code that carries it changes.
const _: () = assert!(core::mem::offset_of!(DrmVersion, _pad) == 12);

// The measured request codes. These are recovered from the runtime binary, so
// they are the contract — if one of them changes, this file is wrong, not the
// constant.
const _: () = assert!(DRM_IOCTL_VERSION == 0xc040_6400);
const _: () = assert!(DRM_IOCTL_GET_UNIQUE == 0xc010_6401);
const _: () = assert!(DRM_IOCTL_GET_MAGIC == 0x8004_6402);
const _: () = assert!(DRM_IOCTL_SET_VERSION == 0xc010_6407);
const _: () = assert!(DRM_IOCTL_GEM_FLINK == 0xc008_640a);
const _: () = assert!(DRM_IOCTL_SET_MASTER == 0x0000_641e);
const _: () = assert!(DRM_IOCTL_DROP_MASTER == 0x0000_641f);
const _: () = assert!(DRM_IOCTL_AGP_ACQUIRE == 0x0000_6430);
const _: () = assert!(DRM_IOCTL_AGP_RELEASE == 0x0000_6431);
const _: () = assert!(DRM_IOCTL_PRIME_HANDLE_TO_FD == 0xc00c_642d);
const _: () = assert!(DRM_IOCTL_PRIME_FD_TO_HANDLE == 0xc00c_642e);
const _: () = assert!(DRM_IOCTL_RKNPU_ACTION == 0xc008_6440);
const _: () = assert!(DRM_IOCTL_RKNPU_SUBMIT == 0xc068_6441);
const _: () = assert!(DRM_IOCTL_RKNPU_MEM_CREATE == 0xc030_6442);
const _: () = assert!(DRM_IOCTL_RKNPU_MEM_MAP == 0xc010_6443);
const _: () = assert!(DRM_IOCTL_RKNPU_MEM_DESTROY == 0xc010_6444);
const _: () = assert!(DRM_IOCTL_RKNPU_MEM_SYNC == 0xc020_6445);

// ---------------------------------------------------------------------------
// Copying them across the boundary
// ---------------------------------------------------------------------------

/// Implements the by-value copy traits for the ABI structs.
///
/// One macro rather than twenty-odd blocks because the argument is the same
/// for every one of them, and stating it once is what keeps it honest: these
/// are plain data, every byte of every one is a named field — the sole
/// implicit padding in the set is spelled out as `DrmVersion::_pad` — and
/// every byte pattern is a valid value of its type. `RknpuSubmit` is covered
/// by the offset assertions below: `priority` ends at 24 and
/// `task_obj_addr` begins there, so it has no implicit padding either. That is exactly the
/// contract [`posix_types::UserWrite`] asks for, and it is why nothing here
/// can leak uninitialized kernel bytes to the caller.
macro_rules! impl_user_copy {
    ($($ty:ty),* $(,)?) => {
        $(
            // SAFETY: plain-old-data ABI struct — all fields scalar, no
            // implicit padding, all bit patterns valid.
            unsafe impl posix_types::UserRead for $ty {}
            // SAFETY: as above. With no padding, a copy-to-user writes only
            // bytes the caller supplied or this kernel set.
            unsafe impl posix_types::UserWrite for $ty {}
        )*
    };
}

impl_user_copy!(
    DrmVersion,
    DrmUnique,
    DrmSetVersion,
    DrmGemFlink,
    DrmPrimeHandle,
    RknpuSubcoreTask,
    RknpuSubmit,
    RknpuMemCreate,
    RknpuMemMap,
    RknpuMemDestroy,
    RknpuMemSync,
    RknpuAction,
);
