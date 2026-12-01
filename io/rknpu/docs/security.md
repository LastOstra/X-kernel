# rknpu-drm — Security

## Trust boundaries

The card is opened by untrusted userspace and every ioctl payload is copied with
the typed user-copy helpers. Buffers are named by `u32` handles scoped to one
open file; a handle from another file, or one that was never created, resolves to
nothing and the request fails.

The kernel trusts the *layout* of the vendor structs only as far as the pinned
size/offset assertions go. `_IOC` folds the structure size into the request
code, so a drifted field renames the ioctl rather than misaligning an argument.

## Threats and controls

| ID | Threat | Impact | Control |
|----|--------|--------|---------|
| T-01 | Handle guessed from another client | Operating on another process's buffer | Handles are per open file; the table is rebuilt for each `open()` and torn down with the file. |
| T-02 | Slice indices outside the submission buffer | Out-of-bounds kernel read, or a job programmed from unrelated memory | `task_at` bounds-checks every descriptor read; a slice outside the buffer refuses the submission. |
| T-03 | Non-contiguous or IOMMU-backed allocation | The runtime trusting an address the device cannot use | `mem_create` refuses those flags with `EINVAL`; it never downgrades them. |
| T-04 | Submission after the engine detached | A job reported as run while nothing executed | Submission with no engine returns `ENODEV`; remove detaches before the hardware is torn down. |
| T-05 | Stale task descriptors | A job computed from the previous iteration's registers | The submission buffer is cleaned to the point of coherency before the cores are armed. |
| T-06 | Mapping a buffer the file does not hold | Reading or writing unrelated physical memory | `mmap` resolves the fd offset through the per-file handle table; an unknown offset is `EINVAL`. |
| T-07 | Closing the fd while a mapping survives | Use-after-free of mapped pages | The VMA holds the dma-buf's keep-alive reference, and `fork` clones it. |
| T-08 | Unknown request | An unanswered probe leaving the runtime in an undefined state | Unknown ioctls are logged with their decoded number and refused; the log line is how the remaining request table announces itself. |
| T-09 | Timeout or status mismatch returns while a core may still DMA | Use-after-free if userspace frees the submission or command buffers | Before submitting, the card snapshots every object in the file under the handle-table lock and holds it across the blocking call; on `Status`/`Timeout` that snapshot is moved to a permanent quarantine, and the engine refuses further submissions. A wedged-engine rejection is a separate error and does not quarantine. |
