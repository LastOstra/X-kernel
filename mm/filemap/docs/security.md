# filemap — Security and Reliability

## Trust Boundaries

`filemap` accepts inputs from:

- `posix/mm` syscall parsing;
- `process/kexec` image mapping setup;
- VFS `File::mmap()` callbacks;
- inode-owned `kvfs::AddressSpace`;
- `MmSpace` fault and clone/relocation paths.

It must not trust raw user input directly. Syscall argument validation belongs
to `posix/mm`.

## Core Invariants

- File content is owned by `kvfs::AddressSpace`, not by filemap runtimes.
- Private file post-write pages are owned by `AnonPrivateObject`.
- Runtime backing identity must match `VmArea.backing()`.
- File-backed object ids must come from the inode-owned
  `kvfs::AddressSpace::object_id()`.
- Object invalidation requests must be derived from registered mapping views,
  not from ad-hoc runtime-local object ids.
- Writable regular-file `MAP_SHARED` must use write-fault dirty tracking:
  initial shared file PTEs are installed without write permission, and the
  first write fault must hold the address-space invalidate lock shared and the
  target folio lock while completing filesystem `page_mkwrite` preparation,
  marking the inode-owned folio dirty, and making the PTE writable. Truncate
  and cache invalidation take the invalidate lock exclusively.
- `mprotect()` must not upgrade existing shared file PTEs directly to writable;
  VMA permissions may become writable, but the PTE remains write-protected
  until a write fault marks the folio dirty.
- For shmem/memfd files, shared writable mapping policy must be checked through
  KFS inode-scoped seal state: `F_SEAL_WRITE` and `F_SEAL_FUTURE_WRITE` reject
  new writable shared mappings and `mprotect(PROT_WRITE)` upgrades, while
  `F_SEAL_WRITE` also rejects shared write faults.
- `FileSharedRuntime::msync` must sync only the inode-owned source mapping; it
  must not touch private anonymous COW state.
- Every shared-file PTE must have a matching pin-table entry: the read-fault
  path inserts the pin while still holding the folio lock inside
  `with_folio_arc_or_create`, and the write-fault path inserts the pin for the
  folio `page_mkwrite` re-fetched. A PTE referencing a folio frame without a
  pin is a frame-lifetime bug, because punch/truncate can drop the folio from
  the cache at any time.
- Pin removal must follow TLB finalization: `drop_pinned_folios` and the
  write-fault replacement of an existing pin must run only after the
  page-table batch covering the removed PTE finished flushing
  (`PageTableMut::finish()`), never before. Dropping the last pin releases
  the frame, so dropping it early lets another CPU's stale TLB entry address
  a freed and possibly reused frame.
- The pin table must move with the PTEs it protects: `mremap` relocation
  shares the table with the relocated runtime, and fork starts the child on a
  fresh empty table. Sharing across fork would let the parent's zaps release
  pins still backing child PTEs; splitting across mremap would let the source
  teardown release pins still backing moved PTEs.

## Failure Handling

- Permission elevation above file flags returns permission errors.
- File-backed faults past EOF return bad-address to the fault layer, which maps
  the condition to the bus-error class.
- Private unmapped faults check the current inode size before reusing retained
  COW state, so truncate's second PTE invalidation cannot be refaulted past EOF.
- COW races return retry-class outcomes instead of corrupting object or PTE
  state.
- Object invalidation apply failures are reported by
  `InvalidateHandle::submit()` as errors rather than silently dropped;
  deferred applications are logged at debug level and remain queued on the
  target.
- Shmem seal policy failures are returned as permission errors before the VMA
  permission or PTE state is upgraded.

## Lifetime Rules

- `FileSharedRuntime` and `FilePrivateRuntime` live as VMA runtime references.
- Both file runtimes keep an `Arc<VfsFile>` and reach the source only through
  `VfsFile::mapping()`; neither runtime keeps a reference to the page-cache
  container. `FileSharedRuntime` additionally holds one `Arc<Mutex<Folio>>`
  per installed PTE in its pin table — a frame-lifetime reference, not a
  content-ownership claim: it keeps the frame allocated but confers no cache
  residency, dirty accounting, or visibility rights.
- `SharedFileSourceAdapter` keeps an `AddressSpaceViewGuard`; dropping the
  runtime unregisters the object view. The guard weakly references the owning
  `AddressSpace` and is not a second content owner.
- `FilePrivateRuntime` owns an `AnonPrivateObject` for private result pages and
  keeps the Linux-like `vm_file` lifetime through `Arc<VfsFile>`; file content
  remains owned by the inode address space.
- `MmSpace` owns VMA metadata and page-table mutation sequencing.

## Locking Rules

- Address-space shape and page-table operations are serialized by the `MmSpace`
  lock and page-table mutation guards.
- `VfsInode` owns the only visible file size and serializes write/truncate with
  its data lock. Shared write faults hold that same lock across EOF recheck,
  filesystem mapping preparation, dirtying, and PTE publication.
  `kvfs::AddressSpace` protects registered views and delegates only folio
  storage to its private cache component.
- Individual folios protect their bytes with per-folio locking.
- Private anon publication and fork/COW state use `AnonPrivateObject`
  prepare/commit contracts.

## Threat Analysis

| ID | Threat | Impact | Trigger | Mitigation |
|----|--------|--------|---------|------------|
| T-01 | Shared-file PTE outlives its folio's cache residency: punch/truncate drops the folio, the frame is freed and reused, and the stale PTE or another CPU's stale TLB entry turns into a cross-mapping physical-frame UAF | High | Deferred invalidation under `MmSpace` lock contention; punch while another process maps the file | Pin table: PTE installation pins the folio handle, the frame cannot return to the allocator while any PTE maps it, and pin removal strictly follows the flush of the batch that removed the PTE |
| T-02 | Deferred invalidation leaves stale reads visible after punch returns | Low | Target `MmSpace` contended during punch | The pin keeps the old frame alive and unreused, so the residual window exposes only stale bytes from the punched mapping, never another mapping's data; the window closes at the target's next drain boundary |

## Known Limitations

- `MS_INVALIDATE`, exact range fsync, and locked-page `EBUSY`
  semantics are not implemented.
- Linux-style refusal to add `F_SEAL_WRITE` while writable shared mappings are
  already active is implemented through KFS shmem writable-shared-page
  accounting and filemap runtime registration.
- The punch residual window is a semantic limitation, not a safety one: a
  deferred target may keep serving stale bytes until it drains; reads do not
  observe zeroes as soon as punch returns.
- Block-size-below-page boundary folios are not coordinated with the
  filesystem: a kept boundary folio may contain blocks the filesystem freed
  in the same punch. Fixing this needs an invalidate-folio-style filesystem
  participation point and is out of scope.
- Advanced Linux behavior such as DAX, THP, readahead, reclaim, swap, memcg,
  and NUMA is out of scope.
