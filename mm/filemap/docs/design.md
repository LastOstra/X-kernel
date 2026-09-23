# filemap — Design

## Position

`filemap` is the MM-side bridge for file-backed mappings.

It is the X-Kernel counterpart of the Linux file mmap bridge spread across
`file_operations::mmap()`, `generic_file_mmap()`, `filemap_fault()`, and the
VMA-side `vm_operations_struct` setup.

It is not a file content owner. File-backed content ownership belongs to the
inode address-space object: `VfsInode::i_mapping -> kvfs::AddressSpace`.
`filemap` receives an opened `kvfs::VfsFile` and borrows the Linux-style
`file->f_mapping` equivalent through `VfsFile::mapping()`.
It depends on the `pagecache` crate only to name the cached `Folio` handle
type (`with_folio_arc_or_create`) so shared-file runtimes can hold one
reference per installed PTE; it never takes a second owner position over the
cache container itself — folio storage, dirty tracking, and truncation remain
entirely in `kvfs::AddressSpace` and its `pagecache::MappingPages`.

## Responsibilities

- Convert file-backed mmap requests into `(VmArea, VmRuntimeRef)`.
- Keep Linux `MAP_SHARED` and `MAP_PRIVATE` file mapping modes explicit.
- Call the VFS `File::mmap()` callback through an internal `MmapMapper`.
- Build file-backed VMA metadata, including file offset, inode id, and path.
- Implement shared file runtime fault handling.
- Implement shared file runtime `msync` dispatch into the inode-owned
  `kvfs::AddressSpace`.
- Enforce shmem/memfd shared writable mapping seal policy through KFS
  inode-scoped checks.
- Implement private file runtime first materialization, EOF checks, file prefix
  handling, and ELF `memsz > filesz` zero-fill semantics.
- Register file object views so `kvfs::AddressSpace` truncate/invalidate work
  can reach `MmSpace`.
- Keep one folio-pin reference per installed shared-file PTE so page-cache
  removal cannot return a mapped frame to the allocator while hardware still
  references it.

## Non-Responsibilities

- It does not own page-cache folios.
- It does not own inode lifecycle.
- It does not define the object/view/invalidate language.
- It does not own private anonymous page state.
- It does not own the VMA tree or page tables.
- It does not parse syscall ABI flags.

Those responsibilities belong to:

- `kvfs`: inode `i_mapping`, `AddressSpace`, and filesystem address-space ops.
- `pagecache`: cache storage algorithms privately owned by `kvfs::AddressSpace`.
- `kvfs`: VFS/open-file facade used by current file descriptor paths.
- `vmobj`: object/view/invalidate language.
- `anon`: private/shared anonymous object ownership.
- `memspace`: VMA tree, page-table mutation, fault dispatch, and invalidate
  consumption.
- `posix/mm`: Linux syscall ABI parsing and errno policy.

## Architecture

```text
posix/mm or process/kexec
  -> filemap public constructor
      -> VFS File::mmap() callback bridge
      -> build FileSharedRuntime or FilePrivateRuntime
      -> build VmArea file metadata
  -> MmSpace::map_runtime_vma()

FileSharedRuntime
  -> SharedFileSourceAdapter
  -> Arc<kvfs::VfsFile>
  -> VfsFile::mapping()
  -> VfsInode::i_mapping / AddressSpace
  -> with_folio_arc_or_create()
  -> map shared folio into PTE, pin the folio handle

msync(MS_SYNC)
  -> MmSpace::msync_range()
  -> FileSharedRuntime::msync()
  -> VfsInode::i_mapping / AddressSpace::writepages_range()
  -> AddressSpaceOperations::writepages()
  -> AddressSpace-owned page-cache writeback

FilePrivateRuntime
  -> Arc<kvfs::VfsFile>
  -> VfsFile::mapping() for first materialization
  -> AnonPrivateObject for post-write private state and fork COW

kvfs::AddressSpace::truncate_setsize() / truncate_pagecache_range()
  -> publish inode::i_size (setsize only)
  -> MappingViewNotifier (first unmap)
  -> internal cached-folio truncate / punch
  -> MappingViewNotifier (second unmap)
  -> MmSpaceInvalidate
  -> InvalidateHandle::submit() -> InvalidateOutcome
  -> MmSpace drain, PTE zap, flushed batch
  -> VmRuntimeOps::drop_pinned_folios() releases the pins behind zapped PTEs
```

## Modules

- `mmap.rs`
  - Public file mmap bridge functions.
  - Internal VFS `MmapMapper` bridge.
  - Shared/private file mapping mode selection.
- `runtime.rs`
  - Common file-backed VMA metadata construction.
  - Source/view registration helpers.
  - `new_file_private_vma()` for executable/image private mappings.
- `shared.rs`
  - `FileSharedRuntime`, the `MAP_SHARED` file-backed `VmRuntimeOps`.
  - The `PinnedFolios` pin table and the install/drop rules that keep pinned
    frames alive for the lifetime of their PTEs (see "Folio Pins Behind
    Shared-File PTEs").
- `private.rs`
  - `FilePrivateRuntime`, the `MAP_PRIVATE` file-backed `VmRuntimeOps`.
  - First materialization from file source and private anonymous COW handoff.
- `invalidate.rs`
  - `MappingViewNotifier` bridge from object-side invalidation into
    `MmSpace`.

## Public API

The crate root intentionally exposes only:

- `FileMmapRequest`
- `mmap_shared_file()`
- `mmap_private_file()`
- `new_file_private_vma()`

Callers must not depend on runtime internals.

## Key Flows

### File-backed `mmap`

```text
sys_mmap
  -> posix/mm parses Linux flags
  -> filemap::mmap_shared_file() or mmap_private_file()
  -> File::mmap(MmapMapper)
  -> FileSharedRuntime or FilePrivateRuntime
  -> VmArea with FileMappingInfo
  -> MmSpace::map_runtime_vma()
```

### Shared file fault

1. `MmSpace` finds the `VmArea` and dispatches to its runtime.
2. `FileSharedRuntime` checks file permissions.
3. The runtime resolves the faulting page's file offset.
4. If the faulting page starts at or beyond current file length, the runtime
   returns object-level bad-address so `MmSpace` can report a bus-error class
   fault.
5. Otherwise the runtime materializes a folio through inode-owned
   `kvfs::AddressSpace` (`with_folio_arc_or_create`), maps the folio into the
   page table, and inserts a pin entry for the fetched folio handle into the
   runtime pin table while the folio lock is still held, so the PTE never
   references a frame the cache could have dropped concurrently.
6. Shared writable mappings initially install the PTE without write permission.
   The first write fault enters `kvfs::AddressSpace::page_mkwrite()`, which
   takes the address-space invalidate lock shared, locks the target folio,
   rechecks EOF, invokes the filesystem preparation callback, marks the folio
   dirty, and only then remaps the PTE writable. The remap binds the frame of
   the folio `page_mkwrite` re-fetched (the PTE may still point at a folio a
   concurrent punch or truncate already dropped), replaces the pin entry with
   the fetched handle, and flushes (`PageTableMut::finish()`) before releasing
   the replaced pin — another CPU may still hold a read-only TLB entry for the
   old frame.
7. `mprotect(PROT_WRITE)` updates VMA permissions but keeps existing shared
   file PTEs write-protected, so write-fault dirty tracking is preserved.
8. For shmem/memfd files, `F_SEAL_WRITE` and `F_SEAL_FUTURE_WRITE` reject new
   writable shared mappings and `mprotect(PROT_WRITE)` upgrades. `F_SEAL_WRITE`
   also rejects later shared write faults.

### Private file fault

1. `FilePrivateRuntime` computes the file source offset and VMA-local page
   prefix.
2. If this is a valid file-backed portion, it copies initial bytes through
   `VfsFile::mapping()` from the inode address space.
3. If this is an executable/image zero-fill tail (`memsz > filesz`), it keeps
   the page faultable and zero-filled.
4. Private page state is prepared and committed through `AnonPrivateObject`.
5. Later write faults use the shared private-anon COW helpers, not filemap-owned
   frame tables.
6. Every unmapped refault rechecks current inode `i_size` before consulting a
   retained private-anon page. This prevents the second truncate unmap from
   being followed by reuse of stale private object state beyond the new EOF.

### Truncate / invalidate

1. The set-length path takes the address-space invalidate lock exclusively,
   then `kvfs::AddressSpace::truncate_setsize()` publishes inode `i_size`.
   The punch path `AddressSpace::truncate_pagecache_range()` holds the same
   lock and leaves `i_size` unchanged.
2. `AddressSpace` emits mapped-view invalidation, truncates or punches its
   private cache storage, then emits a second invalidation for PTEs faulted
   in during the window (and, for set-length, for a private COW race).
3. The registered view notifier calls `MmSpaceInvalidate`, whose
   `InvalidateHandle::submit()` reports whether the target applied the
   request synchronously, deferred it to the target's queue, or no longer
   exists (`InvalidateOutcome`).
4. `MmSpaceInvalidate` submits an `ObjectInvalidateRequest` through
   `InvalidateHandle`.
5. `MmSpace` drains the request and asks the matching runtime to unmap present
   PTEs while preserving VMA metadata. Once the page-table batch covering the
   zapped entries has flushed, memspace calls
   `VmRuntimeOps::drop_pinned_folios()` on the affected runtimes, releasing
   the pins those PTEs held; the last pin may return a frame to the allocator,
   which is why the release strictly follows the flush. A deferred target
   keeps its pins until it drains, so its stale PTEs keep the old frame alive
   and unreusable rather than dangling.

### `msync`

1. `posix/mm` validates raw `MS_*` flags and calls `MmSpace::msync_range()`.
2. `MmSpace` walks VMAs and dispatches shared file overlaps to the runtime.
3. `FileSharedRuntime` converts the VMA overlap to a file object byte range.
4. `AddressSpaceOperations::writepages()` writes back intersecting dirty folios
   through the inode-owned page cache.
5. Private file mappings are not synced because post-write pages are owned by
   `AnonPrivateObject`.

## Folio Pins Behind Shared-File PTEs

A shared-file PTE references a page-cache folio frame, but the MMU keeps no
reference count for it. If punch hole or truncate drops the folio from the
inode address space while such a PTE is installed, the frame could return to
the allocator and be reused — the stale PTE, or a stale TLB entry on another
CPU, then becomes a physical-frame use-after-free. The window is real because
object-side invalidation can be deferred: `InvalidateHandle::submit()` only
queues the request when the target `MmSpace` lock is contended, so the zap
may happen well after the cache mutation (`InvalidateOutcome::Deferred`).

`FileSharedRuntime` closes it with a pin table held by the runtime:

```text
PinnedFolios = Arc<Mutex<BTreeMap<PageIndex, Arc<Mutex<Folio>>>>>
```

one entry per installed object page index, with these rules:

- Install: a read fault pins the fetched folio handle inside the
  `with_folio_arc_or_create` closure — the folio lock is still held, so the
  PTE installed by the same closure can never expose an unpinned frame. A
  write fault re-pins the folio `page_mkwrite` re-fetched, because the PTE
  being remapped may still point at a folio the cache has already dropped.
- Drop: `drop_pins()` removes the entries for a virtual range, translating
  the range to object page indexes through the source offset. It runs only
  from `VmRuntimeOps::drop_pinned_folios()`, which memspace invokes after the
  page-table batch covering the unmapped PTEs finished flushing. When a
  mapping is torn down without a range unmap, the runtime `Drop` releases the
  remaining pins; teardown also completes the flush before dropping runtimes.
- Ordering: installing a pin may happen before any flush, because a pin only
  adds a reference. Dropping a pin must never precede the flush of the batch
  that removed its PTE, otherwise a stale TLB entry on another CPU could
  address an already-reused frame. The write-fault replacement follows the
  same rule: `pgtbl.finish()` runs before the replaced pin is dropped.
- Sharing: `relocate_for_mremap` hands the table (inside the new runtime) to
  the relocated runtime, because `move_pages` relocates the source PTEs and
  the source teardown must not release pins the moved PTEs still need.
  `clone_for_fork` passes a fresh empty table: forked file mappings start
  with no PTEs and the child installs its own pins through fresh faults;
  sharing the parent table would let the parent's zaps drop the child's pins.

The other three backing classes do not need this table, for structural
reasons:

| Backing class | PTE-to-frame discipline |
|---------------|-------------------------|
| File shared | Pin table in this crate; the cache may remove folios at any time. |
| File private | Copy semantics: the fault copies folio bytes into a fresh frame, so the PTE never references the file folio. |
| Anon private | `AnonPrivateObject` handle counting; detached frames are released by `finalize_release()` only after `PageTableMut::finish()`. |
| Anon shared | `Arc<SharedPages>` shared by every runtime is a structural pin; `phys_pages` is a fixed `Vec` with no page-granular removal. |

Residual window (deliberate): after punch hole returns, a target whose request
was deferred may still serve reads through the old PTE until its next fault,
`mprotect`, `unmap`, or exit drains the queue. The pin table makes this window
safe — the old frame cannot be freed or reused, so the reader observes at
most stale bytes, never another mapping's data. Narrowing the window itself
(reads see zeroes as soon as punch returns) would require phase-synchronized
waiting on every target or page-table-granular locking in the apply path, and
is out of scope. Linux provides the analogous safety property through
mmu_gather's flush-before-free ordering (`tlb_flush_mmu()` flushes, then
frees in `mm/mmu_gather.c`) and by unmapping through rmap before removing
cache folios (`truncate_cleanup_folio()`).

## Current Compatibility Boundary

Supported now:

- read-only file `MAP_SHARED`;
- writable regular-file `MAP_SHARED` with write-fault dirty tracking;
- filesystem `page_mkwrite` preparation for shared write faults;
- memfd/shmem `F_SEAL_WRITE` and `F_SEAL_FUTURE_WRITE` enforcement for new
  shared writable mappings and `mprotect(PROT_WRITE)`;
- memfd/shmem `F_SEAL_WRITE` refusal while writable shared mappings are active,
  using filemap runtime registration against KFS inode-scoped shmem state;
- file `MAP_PRIVATE` first fault;
- file-private COW and fork isolation through `AnonPrivateObject`;
- EOF page-start bus-error behavior;
- final file page zero-tail behavior;
- object-driven truncate invalidation for registered views;
- punch-hole driven invalidation for registered views: zapped shared-view
  PTEs release their pins after the flush, deferred targets keep theirs
  until they drain, and a refault after the punch installs a fresh folio.

Not supported by the current filemap runtime:

- readahead/fault-around;
- collapse-range/insert-range;
- DAX, THP, reclaim, swap, memcg, NUMA.
