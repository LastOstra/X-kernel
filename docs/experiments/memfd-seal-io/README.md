# memfd seal regression probes

Problem source: [PR 1310](https://gitee.com/openkylin/x-kernel/pulls/1310),
which reported missing memfd seal enforcement. Linux source defines the
implementation contracts and expected behavior. The original 12-case
probe accompanying that report is extended here with five direct pwrite and
ftruncate boundary cases.

The standalone 17-case C probe covers: page-aligned and
partial-EOF short writes under GROW, native copy short writes, plain allocation
under WRITE, unsupported ZERO_RANGE without size changes, KEEP_SIZE with GROW,
and shared mapping capabilities across read-only protection, unmap and
FUTURE_WRITE. Run the identical guest ELF before and after the patch; the native
Linux executable is an ABI control, not a kernel performance measurement.

```sh
gcc -std=c11 -O2 -Wall -Wextra -Werror memfd-review-probe.c -o seal-native
./seal-native
aarch64-linux-gnu-gcc -std=c11 -O2 -Wall -Wextra -Werror -static \
    memfd-review-probe.c -o seal-aarch64
```

Every JSON row should report pass and the program should exit zero. Setup
errors exit 2 and a failed mapped-byte check exits 3. Retain stdout, stderr,
kernel identity and the original serial log, including failed rows.

Linux source baseline: v6.8, commit
`e8f897f4afef0031fe618a8e94127a0934896aba`. The tag was inspected in the local
Linux git repository; the checkout version is independent of this pinned tag.

The implementation follows these contracts:

- `shmem_write_begin` checks each write chunk under inode serialization;
  `generic_perform_write` returns already committed bytes when a later chunk fails.
- `shmem_setattr` compares against visible `i_size`; `memfd_add_seals` uses
  the same inode serialization as writes and size mutation.
- `shmem_fallocate` validates unsupported modes before mutation, checks GROW
  even with KEEP_SIZE, and retains allocated folios as dirty volatile backing
  without treating allocation as an ordinary write.
  X-Kernel implements plain allocation and KEEP_SIZE here; hole punching retains
  its existing syscall fallback. Unsupported ZERO_RANGE is rejected for both
  anonymous memfds and ordinary named tmpfs files.
- `mapping_map_writable` / `mapping_deny_writable` exclude WRITE sealing
  while a shared VMA has VM_MAYWRITE, independently of its current protection.
- `seal_check_write` clears maximum write permission on new read-only shared
  mappings after WRITE/FUTURE_WRITE; existing capabilities survive FUTURE_WRITE.
- Mapping capability release follows completed PTE/TLB retirement, including
  partial unmap, address-space teardown and failed population.

References pinned to v6.8:

- [shmem_write_begin and shmem_fallocate](https://github.com/torvalds/linux/blob/v6.8/mm/shmem.c)
- [memfd_add_seals](https://github.com/torvalds/linux/blob/v6.8/mm/memfd.c)
- [seal_check_write](https://github.com/torvalds/linux/blob/v6.8/include/linux/mm.h)
- [mapping_map_writable and VM_MAYWRITE](https://github.com/torvalds/linux/blob/v6.8/include/linux/fs.h)

The source-level control is supplemented by actual native Linux observations.

`ext4-zero-range.c` checks a regular ext4 file's ZERO_RANGE fallback. Compile it
with the same flags and pass a writable directory on ext4. It verifies the file
grew to 5120 bytes, its first 1024 bytes survived, and the requested range reads
as zero. The original memfd probe separately verifies shmem rejection and size.
