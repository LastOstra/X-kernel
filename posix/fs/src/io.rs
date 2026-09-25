// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! File I/O syscalls.
//!
//! This module implements file input/output operations including:
//! - Reading and writing (read, write, pread, pwrite, etc.)
//! - Vectored I/O (readv, writev, preadv, pwritev, etc.)
//! - File seeking (lseek, etc.)
//! - Splice and transfer operations (splice, sendfile, etc.)
//! - File synchronization (fsync, fdatasync, etc.)

use alloc::{sync::Arc, vec};
use core::ffi::{c_char, c_int};

use iov_iter::{IovSink, IovSource, iov_iter_dest, iov_iter_source};
use kerrno::{KError, KResult, LinuxError};
use kio::prelude::*;
use kpoll::IoEvents;
use kvfs::{
    FMode, Filename, LookupFlags, LookupIntent, NodeType, OpenFlags, VfsFile, pipe::PipeObject,
};
use linux_raw_sys::general::__kernel_off_t;
use linux_sysno::Sysno;
use osvm::{VirtPtr, VmBytes, VmBytesMut};
use posix_types::{IoVec, IoVectorBuf, IoVectorBufIo, UserConstPtr, UserPtr};

trait RewindBytes {
    fn rewind_bytes(&mut self, count: usize) -> KResult<()>;
}

impl RewindBytes for VmBytes {
    fn rewind_bytes(&mut self, count: usize) -> KResult<()> {
        VmBytes::rewind_bytes(self, count)
    }
}

impl RewindBytes for VmBytesMut {
    fn rewind_bytes(&mut self, count: usize) -> KResult<()> {
        VmBytesMut::rewind_bytes(self, count)
    }
}

impl RewindBytes for IoVectorBufIo {
    fn rewind_bytes(&mut self, count: usize) -> KResult<()> {
        IoVectorBufIo::rewind_bytes(self, count)
    }
}

struct IoSourceAdapter<T>(T);

impl<T> IovSource for IoSourceAdapter<T>
where
    T: Read + IoBuf + RewindBytes,
{
    fn count(&self) -> usize {
        self.0.remaining()
    }

    fn copy_from_iter(&mut self, dst: &mut [u8]) -> KResult<usize> {
        self.0.read(dst)
    }

    fn revert(&mut self, count: usize) -> KResult<()> {
        self.0.rewind_bytes(count)
    }
}

struct IoSinkAdapter<T>(T);

impl<T> IovSink for IoSinkAdapter<T>
where
    T: Write + IoBufMut + RewindBytes,
{
    fn count(&self) -> usize {
        self.0.remaining_mut()
    }

    fn copy_to_iter(&mut self, src: &[u8]) -> KResult<usize> {
        self.0.write(src)
    }

    fn revert(&mut self, count: usize) -> KResult<()> {
        self.0.rewind_bytes(count)
    }
}

fn write_zeros_range(file: &VfsFile, start: u64, end: u64) -> KResult<()> {
    if end <= start {
        return Ok(());
    }

    let zeros = [0u8; 4096];
    let mut pos = start;
    let mut remaining = end - start;
    while remaining > 0 {
        let write_len = remaining.min(zeros.len() as u64) as usize;
        let written = file.write_from(&zeros[..write_len], &mut pos)?;
        if written == 0 {
            return Err(KError::WriteZero);
        }
        remaining -= written as u64;
    }
    Ok(())
}

fn read_file_to_io(file: &VfsFile, dst: impl Write + IoBufMut + RewindBytes) -> KResult<usize> {
    let mut dst = IoSinkAdapter(dst);
    let mut iter = iov_iter_dest(&mut dst);
    file.read_iter(&mut iter)
}

fn read_file_at_to_io(
    file: &VfsFile,
    dst: impl Write + IoBufMut + RewindBytes,
    mut offset: u64,
) -> KResult<usize> {
    reject_positioned_stream_io(file)?;

    let mut dst = IoSinkAdapter(dst);
    let mut iter = iov_iter_dest(&mut dst);
    file.read_iter_from(&mut iter, &mut offset)
}

fn write_file_from_io_with_pos(
    file: &VfsFile,
    src: impl Read + IoBuf + RewindBytes,
    pos: &mut u64,
) -> KResult<usize> {
    let mut src = IoSourceAdapter(src);
    let mut iter = iov_iter_source(&mut src);
    file.write_iter_from(&mut iter, pos)
}

fn write_file_from_io(file: &VfsFile, src: impl Read + IoBuf + RewindBytes) -> KResult<usize> {
    if file.is_stream() {
        let mut pos = 0;
        write_file_from_io_with_pos(file, src, &mut pos)
    } else {
        let mut pos = file.position_lock();
        write_file_from_io_with_pos(file, src, &mut pos)
    }
}

fn write_file_at_from_io(
    file: &VfsFile,
    src: impl Read + IoBuf + RewindBytes,
    mut offset: u64,
) -> KResult<usize> {
    reject_positioned_stream_io(file)?;

    let mut src = IoSourceAdapter(src);
    let mut iter = iov_iter_source(&mut src);
    file.write_iter_from(&mut iter, &mut offset)
}

fn reject_positioned_stream_io(file: &VfsFile) -> KResult<()> {
    if file.is_stream() {
        Err(KError::from(LinuxError::ESPIPE))
    } else {
        Ok(())
    }
}

/// Returns `ENOSYS` for syscalls that are deliberately not implemented
/// (e.g. the new mount API: `fsopen`/`fspick`/`open_tree`, `io_uring_setup`,
/// `fanotify_init`). User space probes these and falls back to a supported
/// path on `ENOSYS`, so the failure is expected and not worth a warning per
/// call. Logged at `debug!` for diagnosability.
pub fn sys_dummy_fd(sysno: Sysno) -> KResult<isize> {
    debug!("Unsupported syscall requested dummy fd: {sysno}");
    Err(KError::Unsupported)
}

/// Read data from the file indicated by `fd`.
///
/// Return the read size if success.
pub fn sys_read(fd: i32, buf: UserPtr<u8>, len: usize) -> KResult<isize> {
    debug!("sys_read <= fd: {fd}, buf: {:p}, len: {len}", buf.as_ptr());
    // Get the file object and perform the read operation into the user buffer
    let file = kprocess::current_resources().get_file(fd)?;
    Ok(read_file_to_io(&file, VmBytesMut::new(buf.as_ptr().cast_mut(), len))? as _)
}

/// Vectored read into multiple buffers.
pub fn sys_readv(fd: i32, iov: UserConstPtr<IoVec>, iovcnt: usize) -> KResult<isize> {
    debug!("sys_readv <= fd: {fd}, iovcnt: {iovcnt}");
    // Vectored read - read data into multiple buffers in a single operation
    let f = kprocess::current_resources().get_file(fd)?;
    let iov = IoVectorBuf::from_iovecs(IoVec::load_from_user(iov, iovcnt)?)?;
    read_file_to_io(&f, iov.into_io()).map(|n| n as _)
}

/// Write data to the file indicated by `fd`.
///
/// Return the written size if success.
pub fn sys_write(fd: i32, buf: UserConstPtr<u8>, len: usize) -> KResult<isize> {
    debug!("sys_write <= fd: {fd}, buf: {:p}, len: {len}", buf.as_ptr());
    let file = kprocess::current_resources().get_file(fd)?;
    Ok(write_file_from_io(&file, VmBytes::new(buf.as_ptr(), len))? as _)
}

/// Vectored write from multiple buffers.
pub fn sys_writev(fd: i32, iov: UserConstPtr<IoVec>, iovcnt: usize) -> KResult<isize> {
    debug!("sys_writev <= fd: {fd}, iovcnt: {iovcnt}");
    // Vectored write - write data from multiple buffers in a single operation
    let f = kprocess::current_resources().get_file(fd)?;
    let iov = IoVectorBuf::from_iovecs(IoVec::load_from_user(iov, iovcnt)?)?;
    write_file_from_io(&f, iov.into_io()).map(|n| n as _)
}

/// Repositions the read/write file offset.
pub fn sys_lseek(fd: c_int, offset: __kernel_off_t, whence: c_int) -> KResult<isize> {
    debug!("sys_lseek <= {fd} {offset} {whence}");
    let file = kprocess::current_resources().get_file(fd)?;
    Ok(file.llseek(offset, whence)? as _)
}

/// Truncates a file to a specified length by path.
pub fn sys_truncate(path: UserConstPtr<c_char>, length: __kernel_off_t) -> KResult<isize> {
    let path = path.load_string()?;
    debug!("sys_truncate <= {path:?} {length}");
    // Truncate file to specified length - opens file by path
    if length < 0 {
        return Err(KError::InvalidInput);
    }
    let fs_struct = kprocess::current_user_process_fs_context();
    let fs = fs_struct.lock();
    let cred = kprocess::current_cred();
    let loc = Filename::new(path.as_str()).lookup_at(
        fs.root(),
        fs.pwd(),
        LookupIntent::Open,
        LookupFlags::follow(),
        &cred,
    )?;
    loc.truncate(length as _, &cred)?;
    Ok(0)
}

/// Truncates a file to a specified length by file descriptor.
pub fn sys_ftruncate(fd: c_int, length: __kernel_off_t) -> KResult<isize> {
    debug!("sys_ftruncate <= {fd} {length}");
    // Truncate file descriptor to specified length
    if length < 0 {
        return Err(KError::InvalidInput);
    }
    let f = kprocess::current_resources().get_file(fd)?;
    f.truncate(length as _)?;
    Ok(0)
}

/// Preallocates disk space for a file.
pub fn sys_fallocate(
    fd: c_int,
    mode: u32,
    offset: __kernel_off_t,
    len: __kernel_off_t,
) -> KResult<isize> {
    debug!("sys_fallocate <= fd: {fd}, mode: {mode}, offset: {offset}, len: {len}");
    // Allocate/deallocate disk space for a file.
    // Supported modes:
    // - preallocate (mode 0, optionally KEEP_SIZE)
    // - PUNCH_HOLE (requires KEEP_SIZE)
    // - ZERO_RANGE (with/without KEEP_SIZE)
    // - COLLAPSE_RANGE (byte-range remove)
    // - INSERT_RANGE (byte-range insert zeroes)
    // - UNSHARE_RANGE (no-op on non-reflink backend)
    const FALLOC_FL_KEEP_SIZE: u32 = 0x01;
    const FALLOC_FL_PUNCH_HOLE: u32 = 0x02;
    const FALLOC_FL_COLLAPSE_RANGE: u32 = 0x08;
    const FALLOC_FL_ZERO_RANGE: u32 = 0x10;
    const FALLOC_FL_INSERT_RANGE: u32 = 0x20;
    const FALLOC_FL_UNSHARE_RANGE: u32 = 0x40;

    if offset < 0 || len < 0 {
        return Err(KError::InvalidInput);
    }
    if len == 0 {
        return Ok(0);
    }

    let keep_size = (mode & FALLOC_FL_KEEP_SIZE) != 0;
    let base_mode = mode & !FALLOC_FL_KEEP_SIZE;

    let f = kprocess::current_resources().get_file(fd)?;
    f.verify_mode(FMode::WRITE)?;

    let start = offset as u64;
    let len_u = len as u64;
    let end = start.checked_add(len_u).ok_or(KError::InvalidInput)?;
    let old_size = f.size();

    match base_mode {
        // Standard preallocation behavior in our current implementation.
        0 => {
            if !keep_size {
                let target_size = old_size.max(end);
                if target_size > old_size {
                    // Some backends may delay i_size visibility on set_len-only growth.
                    // Force EOF advancement with a single-byte write at target_size - 1.
                    let z = [0u8; 1];
                    let mut pos = target_size - 1;
                    let written = f.write_from(&z[..], &mut pos)?;
                    if written != 1 {
                        return Err(KError::WriteZero);
                    }
                }
            }
        }
        // Emulate punch hole by zeroing existing file range.
        FALLOC_FL_PUNCH_HOLE => {
            // PUNCH_HOLE requires KEEP_SIZE.
            if !keep_size {
                return Err(KError::InvalidInput);
            }
            let target_end = end.min(old_size);
            if target_end <= start {
                return Ok(0);
            }

            write_zeros_range(&f, start, target_end)?;
        }
        // Emulate zero-range by writing zeros to the range.
        FALLOC_FL_ZERO_RANGE => {
            // KEEP_SIZE: only affect visible bytes in current file size.
            // Avoid temporary i_size growth, which can perturb extent metadata
            // on backends with incomplete hole/truncate handling.
            let target_end = if keep_size { end.min(old_size) } else { end };
            if target_end <= start {
                return Ok(0);
            }

            if !keep_size && target_end > old_size {
                f.truncate(target_end)?;
            }

            write_zeros_range(&f, start, target_end)?;
        }
        // On non-reflink filesystems, emulate unshare by preallocating range semantics.
        FALLOC_FL_UNSHARE_RANGE => {
            if !keep_size {
                let target_size = old_size.max(end);
                if target_size > old_size {
                    let z = [0u8; 1];
                    let mut pos = target_size - 1;
                    let written = f.write_from(&z[..], &mut pos)?;
                    if written != 1 {
                        return Err(KError::WriteZero);
                    }
                }
            }
        }
        // Remove [start, end) and shift following bytes left.
        FALLOC_FL_COLLAPSE_RANGE => {
            // COLLAPSE_RANGE does not allow KEEP_SIZE.
            if keep_size {
                return Err(KError::InvalidInput);
            }
            if end > old_size {
                return Err(KError::InvalidInput);
            }
            if start >= old_size {
                return Err(KError::InvalidInput);
            }

            let removed = end - start;
            if removed == 0 {
                return Ok(0);
            }
            f.fallocate(base_mode, start, len_u)?;
        }
        // Insert zero-filled [start, start+len) and shift tail right.
        FALLOC_FL_INSERT_RANGE => {
            // INSERT_RANGE does not allow KEEP_SIZE.
            if keep_size {
                return Err(KError::InvalidInput);
            }
            if start > old_size {
                return Err(KError::InvalidInput);
            }

            let insert_len = len_u;
            if insert_len == 0 {
                return Ok(0);
            }
            f.fallocate(base_mode, start, len_u)?;
        }
        // Other mode combinations are not supported.
        _ => return Err(KError::Unsupported),
    }

    Ok(0)
}

/// Synchronizes a file's in-core state with storage.
pub fn sys_fsync(fd: c_int) -> KResult<isize> {
    debug!("sys_fsync <= {fd}");
    // Synchronize file to disk - syncs both data and metadata
    let file = kprocess::current_resources().get_file(fd)?;
    file.fsync(false)?;
    Ok(0)
}

/// Synchronizes file data and the metadata needed to retrieve it with storage.
pub fn sys_fdatasync(fd: c_int) -> KResult<isize> {
    debug!("sys_fdatasync <= {fd}");
    let file = kprocess::current_resources().get_file(fd)?;
    file.fsync(true)?;
    Ok(0)
}

/// Provides access pattern advice for a file region.
pub fn sys_fadvise64(
    fd: c_int,
    offset: __kernel_off_t,
    len: __kernel_off_t,
    advice: u32,
) -> KResult<isize> {
    debug!("sys_fadvise64 <= fd: {fd}, offset: {offset}, len: {len}, advice: {advice}");
    // Provide hints to kernel about how file will be accessed
    // Currently not fully implemented - pipes are not supported
    let file = kprocess::current_resources().get_file(fd)?;
    if PipeObject::from_file(&file).is_ok() {
        return Err(KError::BrokenPipe);
    }
    if advice > 5 {
        return Err(KError::InvalidInput);
    }
    Ok(0)
}

/// Reads from a file at a given offset without changing the file position.
pub fn sys_pread64(
    fd: c_int,
    buf: UserPtr<u8>,
    len: usize,
    offset: __kernel_off_t,
) -> KResult<isize> {
    // Read from file at specific offset without changing file position
    if offset < 0 {
        return Err(KError::InvalidInput);
    }
    let f = kprocess::current_resources().get_file(fd)?;
    reject_positioned_stream_io(&f)?;
    let read = read_file_at_to_io(
        &f,
        VmBytesMut::new(buf.as_ptr().cast_mut(), len),
        offset as _,
    )?;
    Ok(read as _)
}

/// Writes to a file at a given offset without changing the file position.
pub fn sys_pwrite64(
    fd: c_int,
    buf: UserConstPtr<u8>,
    len: usize,
    offset: __kernel_off_t,
) -> KResult<isize> {
    // Write to file at specific offset without changing file position
    if offset < 0 {
        return Err(KError::InvalidInput);
    }
    let f = kprocess::current_resources().get_file(fd)?;
    reject_positioned_stream_io(&f)?;
    if len == 0 {
        return Ok(0);
    }
    let write = write_file_at_from_io(&f, VmBytes::new(buf.as_ptr(), len), offset as _)?;
    Ok(write as _)
}

/// Vectored read at a given offset.
pub fn sys_preadv(
    fd: c_int,
    iov: UserConstPtr<IoVec>,
    iovcnt: usize,
    offset: __kernel_off_t,
) -> KResult<isize> {
    // Vectored read at specific offset - delegates to preadv2 with flags=0
    if offset < 0 {
        return Err(KError::InvalidInput);
    }
    sys_preadv2(fd, iov, iovcnt, offset, 0)
}

/// Vectored write at a given offset.
pub fn sys_pwritev(
    fd: c_int,
    iov: UserConstPtr<IoVec>,
    iovcnt: usize,
    offset: __kernel_off_t,
) -> KResult<isize> {
    // Vectored write at specific offset - delegates to pwritev2 with flags=0
    if offset < 0 {
        return Err(KError::InvalidInput);
    }
    sys_pwritev2(fd, iov, iovcnt, offset, 0)
}

/// Vectored read at a given offset with flags.
pub fn sys_preadv2(
    fd: c_int,
    iov: UserConstPtr<IoVec>,
    iovcnt: usize,
    offset: __kernel_off_t,
    flags: u32,
) -> KResult<isize> {
    debug!("sys_preadv2 <= fd: {fd}, iovcnt: {iovcnt}, offset: {offset}, flags: {flags}");
    // Vectored read at specific offset with optional flags
    if offset < -1 {
        return Err(KError::InvalidInput);
    }
    if flags != 0 {
        return Err(KError::Unsupported);
    }
    let f = kprocess::current_resources().get_file(fd)?;
    if offset != -1 {
        reject_positioned_stream_io(&f)?;
    }
    let iov = IoVectorBuf::from_iovecs(IoVec::load_from_user(iov, iovcnt)?)?;
    if offset == -1 {
        read_file_to_io(&f, iov.into_io()).map(|n| n as _)
    } else {
        read_file_at_to_io(&f, iov.into_io(), offset as _).map(|n| n as _)
    }
}

/// Vectored write at a given offset with flags.
pub fn sys_pwritev2(
    fd: c_int,
    iov: UserConstPtr<IoVec>,
    iovcnt: usize,
    offset: __kernel_off_t,
    flags: u32,
) -> KResult<isize> {
    debug!("sys_pwritev2 <= fd: {fd}, iovcnt: {iovcnt}, offset: {offset}, flags: {flags}");
    // Vectored write at specific offset with optional flags.
    if offset < -1 {
        return Err(KError::InvalidInput);
    }
    if flags != 0 {
        return Err(KError::Unsupported);
    }
    let f = kprocess::current_resources().get_file(fd)?;
    if offset != -1 {
        reject_positioned_stream_io(&f)?;
    }
    let iov = IoVectorBuf::from_iovecs(IoVec::load_from_user(iov, iovcnt)?)?;
    if offset == -1 {
        write_file_from_io(&f, iov.into_io()).map(|n| n as _)
    } else {
        write_file_at_from_io(&f, iov.into_io(), offset as _).map(|n| n as _)
    }
}

/// Helper for sendfile, splice and copy_file_range operations.
///
/// Each side either uses the open file description position ([`SendFile::Direct`])
/// or a fixed kernel-owned offset that was read from user memory once when the
/// operation started ([`SendFile::Offset`]). Keeping the value in the kernel
/// for the whole copy matches Linux `get_offsets()` and stops a concurrent
/// writer to the user offset from changing the range after it was validated.
enum SendFile {
    Direct(Arc<VfsFile>),
    Offset(Arc<VfsFile>, u64),
}

impl SendFile {
    /// Check if data is available for reading
    fn has_data(&self) -> bool {
        let file = match self {
            SendFile::Direct(file) | SendFile::Offset(file, _) => file,
        };
        file.poll().contains(IoEvents::IN)
    }

    /// Returns the kernel-owned offset for a fixed-position side.
    fn offset(&self) -> Option<u64> {
        match self {
            SendFile::Direct(_) => None,
            SendFile::Offset(_, offset) => Some(*offset),
        }
    }

    /// Read from this file, either at current position or from fixed offset
    fn read(&mut self, buf: &mut [u8]) -> KResult<usize> {
        match self {
            SendFile::Direct(file) => file.read(buf),
            SendFile::Offset(file, offset) => {
                reject_positioned_stream_io(file)?;
                file.read_from(buf, offset)
            }
        }
    }

    /// Write to this file, either at current position or to fixed offset
    fn write(&mut self, buf: &[u8]) -> KResult<usize> {
        match self {
            SendFile::Direct(file) => file.write(buf),
            SendFile::Offset(file, offset) => {
                reject_positioned_stream_io(file)?;
                file.write_from(buf, offset)
            }
        }
    }
}

/// Core implementation for sendfile/splice/copy_file_range
/// Copies data from source to destination with buffering
fn do_send(src: &mut SendFile, dst: &mut SendFile, len: usize) -> KResult<usize> {
    let mut buf = vec![0; 0x1000]; // 4KB intermediate buffer
    let mut total_written = 0;
    let mut remaining = len;

    while remaining > 0 {
        // After first successful write, stop if no more data available
        if total_written > 0 && !src.has_data() {
            break;
        }
        let to_read = buf.len().min(remaining);
        // Try to read - WouldBlock is acceptable if we've already written some data
        let bytes_read = match src.read(&mut buf[..to_read]) {
            Ok(n) => n,
            Err(KError::WouldBlock) if total_written > 0 => break,
            Err(e) => return Err(e),
        };
        if bytes_read == 0 {
            break; // EOF reached
        }

        // The destination may accept only part of the read data. Retry the
        // remainder before giving up so bytes already consumed from the source
        // are not silently dropped.
        let mut written = 0;
        while written < bytes_read {
            let n = dst.write(&buf[written..bytes_read])?;
            if n == 0 {
                break; // No forward progress; stop instead of spinning.
            }
            written += n;
        }

        total_written += written;
        remaining -= written;
        if written < bytes_read {
            break; // Destination is full or blocked.
        }
    }

    Ok(total_written)
}

/// Efficiently transfer data from in_fd to out_fd without going through user space
/// Transfers data from one file descriptor to another.
pub fn sys_sendfile(
    out_fd: c_int,
    in_fd: c_int,
    offset: UserPtr<u64>,
    len: usize,
) -> KResult<isize> {
    debug!(
        "sys_sendfile <= out_fd: {}, in_fd: {}, offset: {}, len: {}",
        out_fd,
        in_fd,
        !offset.is_null(),
        len
    );

    // Source can use fixed offset or current file position
    let resources = kprocess::current_resources();
    let mut src = if !offset.is_null() {
        let start = offset.read_vm()?;
        // Check offset fits in 32-bit range (legacy syscall limitation)
        if start > u32::MAX as u64 {
            return Err(KError::InvalidInput);
        }
        SendFile::Offset(resources.get_file(in_fd)?, start)
    } else {
        SendFile::Direct(resources.get_file(in_fd)?)
    };

    // Destination always uses current file position
    let mut dst = SendFile::Direct(resources.get_file(out_fd)?);

    let written = do_send(&mut src, &mut dst, len)?;
    if let Some(pos) = src.offset() {
        offset.write_vm(pos)?;
    }
    Ok(written as isize)
}

/// Checks the Linux `copy_file_range(2)` preconditions for the descriptor pair
/// and the resolved, already-shortened source/target ranges.
///
/// Mirrors Linux `generic_file_rw_checks` plus the same-superblock and
/// same-file-overlap checks: directories and non-regular files are rejected,
/// `fd_in` must be readable, `fd_out` must be writable and not `O_APPEND`, both
/// files must share a superblock, and same-file overlapping ranges are refused.
/// Rejecting these before copying is what lets a synchronous kernel stay safe
/// for the Go runtime: runc relays container stdio pipes with
/// `copy_file_range`, and a blocking pipe forwarding would park the whole
/// M-thread. Go treats `EINVAL`/`EXDEV` as "not supported" and falls back to
/// netpoll-registered `read`+`write`, which never blocks a thread in the
/// synchronous model.
///
/// `count` must be the requested length already shortened to the source EOF, as
/// Linux does, so a request beyond EOF is not misreported as overlapping.
///
/// # Errors
///
/// - [`EISDIR`]: either descriptor names a directory;
/// - [`EINVAL`]: either descriptor is not a regular file, or the two
///   descriptors name the same file and the `count`-byte ranges beginning at
///   `in_start`/`out_start` overlap (the chunked copy would otherwise read
///   bytes this same call has already rewritten);
/// - [`EBADF`]: `fd_in` is not open for reading, `fd_out` is not open for
///   writing, or `fd_out` carries `O_APPEND`;
/// - [`EXDEV`]: the two files do not share a superblock (Linux pre-5.3
///   semantics; KVFS has no cross-filesystem splice fallback).
///
/// [`EISDIR`]: LinuxError::EISDIR
/// [`EINVAL`]: LinuxError::EINVAL
/// [`EBADF`]: LinuxError::EBADF
/// [`EXDEV`]: LinuxError::EXDEV
fn verify_copy_file_range(
    in_file: &VfsFile,
    out_file: &VfsFile,
    in_start: u64,
    out_start: u64,
    count: u64,
) -> KResult<()> {
    let in_inode = in_file.inode();
    let out_inode = out_file.inode();
    if in_inode.node_type() == NodeType::Directory || out_inode.node_type() == NodeType::Directory {
        return Err(LinuxError::EISDIR.into());
    }
    if in_inode.node_type() != NodeType::RegularFile
        || out_inode.node_type() != NodeType::RegularFile
    {
        return Err(LinuxError::EINVAL.into());
    }
    in_file
        .verify_mode(FMode::READ)
        .map_err(|_| LinuxError::EBADF)?;
    out_file
        .verify_mode(FMode::WRITE)
        .map_err(|_| LinuxError::EBADF)?;
    if out_file.flags().contains(OpenFlags::APPEND) {
        return Err(LinuxError::EBADF.into());
    }
    if !Arc::ptr_eq(&in_inode.super_block()?, &out_inode.super_block()?) {
        return Err(LinuxError::EXDEV.into());
    }
    // Linux forbids overlapping ranges within the same file; a `count == 0`
    // request never overlaps and remains a no-op success.
    if Arc::ptr_eq(in_inode, out_inode)
        && in_start < out_start.saturating_add(count)
        && out_start < in_start.saturating_add(count)
    {
        return Err(LinuxError::EINVAL.into());
    }
    Ok(())
}

/// Shortens a `copy_file_range(2)` request to the source EOF, mirroring Linux
/// `generic_copy_file_checks`: a start at or past EOF copies nothing, otherwise
/// the request is clamped to `in_size - in_start`. The overlap check then runs
/// on this shortened length so a request past EOF is not misreported as
/// overlapping.
fn copy_file_range_count(in_size: u64, in_start: u64, requested: u64) -> u64 {
    if in_start >= in_size {
        0
    } else {
        core::cmp::min(requested, in_size - in_start)
    }
}

/// Copy data from one file to another, both with optional fixed offsets
/// Copies a range of bytes between two file descriptors.
///
/// Aligns the accepted descriptor pair with Linux: both descriptors must name
/// regular files on the same filesystem (`flags == 0`), `fd_in` must be
/// readable, `fd_out` must be writable and not `O_APPEND`, and the request is
/// shortened to the source EOF before the same-file overlap check. The offsets
/// are read from user memory once and written back once, so a concurrent update
/// cannot change the validated range. Every rejection happens before any byte is
/// copied and without touching the offsets, so a blocking source can never stall
/// a synchronous thread and force a user-space fallback.
///
/// # Errors
///
/// - [`EINVAL`]: `flags` is non-zero, a non-null offset is negative, either
///   descriptor is not a regular file, or the two descriptors name the same
///   file with overlapping source and target ranges;
/// - [`EISDIR`]: either descriptor names a directory;
/// - [`EBADF`]: a descriptor number is not open, `fd_in` is not readable,
///   `fd_out` is not writable, or `fd_out` carries `O_APPEND`;
/// - [`EXDEV`]: the two files do not share a superblock;
/// - errors raised by the underlying file objects while `do_send` reads from
///   the source or writes to the destination (for example `EAGAIN` for a
///   non-blocking source, or `EFAULT` when a user offset cannot be copied).
///
/// [`EINVAL`]: LinuxError::EINVAL
/// [`EISDIR`]: LinuxError::EISDIR
/// [`EBADF`]: LinuxError::EBADF
/// [`EXDEV`]: LinuxError::EXDEV
pub fn sys_copy_file_range(
    fd_in: c_int,
    off_in: UserPtr<i64>,
    fd_out: c_int,
    off_out: UserPtr<i64>,
    len: usize,
    flags: u32,
) -> KResult<isize> {
    debug!(
        "sys_copy_file_range <= fd_in: {}, off_in: {}, fd_out: {}, off_out: {}, len: {}, flags: {}",
        fd_in,
        !off_in.is_null(),
        fd_out,
        !off_out.is_null(),
        len,
        flags
    );

    if flags != 0 {
        return Err(LinuxError::EINVAL.into());
    }

    let resources = kprocess::current_resources();
    let in_file = resources.get_file(fd_in)?;
    let out_file = resources.get_file(fd_out)?;

    // Resolve the effective starts once: a null offset pointer means the copy
    // uses (and advances) the open file description position. Linux rejects a
    // negative `off_t` with EINVAL.
    let in_start = if off_in.is_null() {
        in_file.position()
    } else {
        let raw = off_in.read_vm()?;
        if raw < 0 {
            return Err(LinuxError::EINVAL.into());
        }
        raw as u64
    };
    let out_start = if off_out.is_null() {
        out_file.position()
    } else {
        let raw = off_out.read_vm()?;
        if raw < 0 {
            return Err(LinuxError::EINVAL.into());
        }
        raw as u64
    };

    // Linux shortens the request to the source EOF before the overlap check, so
    // a request past EOF is not misreported as overlapping.
    let in_size = in_file.size();
    let count = copy_file_range_count(in_size, in_start, len as u64);

    verify_copy_file_range(&in_file, &out_file, in_start, out_start, count)?;

    // The offsets are kernel-owned snapshots now; the user pointers are written
    // back only once after the copy completes.
    let mut src = if off_in.is_null() {
        SendFile::Direct(in_file)
    } else {
        SendFile::Offset(in_file, in_start)
    };
    let mut dst = if off_out.is_null() {
        SendFile::Direct(out_file)
    } else {
        SendFile::Offset(out_file, out_start)
    };

    let written = do_send(&mut src, &mut dst, count as usize)?;
    if let Some(pos) = src.offset() {
        off_in.write_vm(pos as i64)?;
    }
    if let Some(pos) = dst.offset() {
        off_out.write_vm(pos as i64)?;
    }
    Ok(written as isize)
}

/// Move data between file descriptors, with at least one being a pipe
/// Splice can connect pipes to regular files or between pipes without user-space buffering
pub fn sys_splice(
    fd_in: c_int,
    off_in: UserPtr<i64>,
    fd_out: c_int,
    off_out: UserPtr<i64>,
    len: usize,
    _flags: u32,
) -> KResult<isize> {
    debug!(
        "sys_splice <= fd_in: {}, off_in: {}, fd_out: {}, off_out: {}, len: {}, flags: {}",
        fd_in,
        !off_in.is_null(),
        fd_out,
        !off_out.is_null(),
        len,
        _flags
    );

    // Track if we have a pipe - at least one must be present for splice
    let mut has_pipe = false;

    let resources = kprocess::current_resources();

    // Setup source: either with fixed offset or using current position
    let mut src = if !off_in.is_null() {
        // Fixed offset must be non-negative.
        let start = off_in.read_vm()?;
        if start < 0 {
            return Err(KError::InvalidInput);
        }
        SendFile::Offset(resources.get_file(fd_in)?, start as u64)
    } else {
        let file = resources.get_file(fd_in)?;
        if PipeObject::from_file(&file).is_ok() {
            if !file.mode().contains(FMode::READ) {
                return Err(KError::BadFileDescriptor);
            }
            has_pipe = true;
        }
        if file.is_path() {
            return Err(KError::InvalidInput);
        }
        SendFile::Direct(file)
    };

    // Setup destination: either with fixed offset or using current position
    let mut dst = if !off_out.is_null() {
        // Fixed offset must be non-negative.
        let start = off_out.read_vm()?;
        if start < 0 {
            return Err(KError::InvalidInput);
        }
        SendFile::Offset(resources.get_file(fd_out)?, start as u64)
    } else {
        let file = resources.get_file(fd_out)?;
        if PipeObject::from_file(&file).is_ok() {
            if !file.mode().contains(FMode::WRITE) {
                return Err(KError::BadFileDescriptor);
            }
            has_pipe = true;
        }
        if file.flags().contains(OpenFlags::APPEND) {
            return Err(KError::InvalidInput);
        }
        file.write(b"")?;
        SendFile::Direct(file)
    };

    // At least one of source or destination must be a pipe
    if !has_pipe {
        return Err(KError::InvalidInput);
    }

    let written = do_send(&mut src, &mut dst, len)?;
    if let Some(pos) = src.offset() {
        off_in.write_vm(pos as i64)?;
    }
    if let Some(pos) = dst.offset() {
        off_out.write_vm(pos as i64)?;
    }
    Ok(written as isize)
}

#[cfg(unittest)]
mod tests {
    use alloc::sync::Arc;

    use kcred::initial_cred;
    use kvfs::{
        DentryOperations, FMode, FileOperations, FileSystemType, Mount, NodeFlags, NodePermission,
        NodeType, OpenFlags, Umode, VfsInode, VfsInodeInit, VfsResult, empty_inode_operations,
        get_next_ino, libfs::new_pseudo_super_block,
    };
    use unittest::{assert, assert_eq, def_test};

    use super::*;

    struct TestDentryOperations;
    static TEST_DENTRY_OPERATIONS: TestDentryOperations = TestDentryOperations;
    impl DentryOperations for TestDentryOperations {}

    static CFR_TEST_FS_A: FileSystemType = FileSystemType::internal("cfr-test-a");
    static CFR_TEST_FS_B: FileSystemType = FileSystemType::internal("cfr-test-b");

    /// A file-operation table that never performs real I/O; the precondition
    /// checks under test only inspect the inode type and superblock.
    struct NoopFileOperations;
    impl FileOperations for NoopFileOperations {}

    fn test_mount(fs_type: &'static FileSystemType) -> Arc<Mount> {
        let super_block = new_pseudo_super_block(fs_type, 0x4346_5254, &TEST_DENTRY_OPERATIONS);
        Mount::new_root(&super_block)
    }

    fn pseudo_file(mount: &Arc<Mount>, node_type: NodeType, name: &str) -> VfsResult<Arc<VfsFile>> {
        pseudo_file_with(
            mount,
            node_type,
            name,
            FMode::READ | FMode::WRITE,
            OpenFlags::empty(),
        )
    }

    fn pseudo_file_with(
        mount: &Arc<Mount>,
        node_type: NodeType,
        name: &str,
        f_mode: FMode,
        open_flags: OpenFlags,
    ) -> VfsResult<Arc<VfsFile>> {
        let mode = match node_type {
            NodeType::Directory => NodePermission::from_bits_truncate(0o555),
            _ => NodePermission::OWNER_READ | NodePermission::OWNER_WRITE,
        };
        let init = VfsInodeInit::new(get_next_ino(), 0, Umode::new(node_type, mode));
        let inode = VfsInode::new_file_with_operations(
            Arc::new(()),
            empty_inode_operations(),
            Arc::new(NoopFileOperations),
            NodeFlags::empty(),
            init,
        );
        mount.alloc_file_pseudo(
            inode,
            name,
            f_mode,
            open_flags,
            Arc::new(NoopFileOperations),
            initial_cred(),
        )
    }

    #[def_test]
    fn copy_file_range_rejects_non_regular_files_with_einval() {
        let mount = test_mount(&CFR_TEST_FS_A);
        let pipe = pseudo_file(&mount, NodeType::Fifo, "stdio").expect("pipe file opens");
        let regular = pseudo_file(&mount, NodeType::RegularFile, "out").expect("file opens");

        assert_eq!(
            verify_copy_file_range(&pipe, &regular, 0, 0, 0x1000),
            Err(LinuxError::EINVAL.into())
        );
        assert_eq!(
            verify_copy_file_range(&regular, &pipe, 0, 0, 0x1000),
            Err(LinuxError::EINVAL.into())
        );
        assert_eq!(
            verify_copy_file_range(&pipe, &pipe, 0, 0, 0x1000),
            Err(LinuxError::EINVAL.into())
        );
    }

    #[def_test]
    fn copy_file_range_rejects_directories_with_eisdir() {
        let mount = test_mount(&CFR_TEST_FS_A);
        let dir = pseudo_file(&mount, NodeType::Directory, "dir").expect("dir file opens");
        let regular = pseudo_file(&mount, NodeType::RegularFile, "out").expect("file opens");

        assert_eq!(
            verify_copy_file_range(&dir, &regular, 0, 0, 0x1000),
            Err(LinuxError::EISDIR.into())
        );
        assert_eq!(
            verify_copy_file_range(&regular, &dir, 0, 0, 0x1000),
            Err(LinuxError::EISDIR.into())
        );
    }

    #[def_test]
    fn copy_file_range_rejects_cross_superblock_with_exdev() {
        let first_mount = test_mount(&CFR_TEST_FS_A);
        let second_mount = test_mount(&CFR_TEST_FS_B);
        let in_file = pseudo_file(&first_mount, NodeType::RegularFile, "in").expect("file opens");
        let out_file =
            pseudo_file(&second_mount, NodeType::RegularFile, "out").expect("file opens");

        assert_eq!(
            verify_copy_file_range(&in_file, &out_file, 0, 0, 0x1000),
            Err(LinuxError::EXDEV.into())
        );
    }

    #[def_test]
    fn copy_file_range_accepts_regular_files_on_one_superblock() {
        let mount = test_mount(&CFR_TEST_FS_A);
        let in_file = pseudo_file(&mount, NodeType::RegularFile, "in").expect("file opens");
        let out_file = pseudo_file(&mount, NodeType::RegularFile, "out").expect("file opens");

        assert!(verify_copy_file_range(&in_file, &out_file, 0, 0, 0x1000).is_ok());
        assert!(verify_copy_file_range(&out_file, &in_file, 0, 0, 0x1000).is_ok());
    }

    #[def_test]
    fn copy_file_range_rejects_overlapping_same_file_ranges_with_einval() {
        let mount = test_mount(&CFR_TEST_FS_A);
        let file = pseudo_file(&mount, NodeType::RegularFile, "same").expect("file opens");

        // [0, 100) and [50, 150) on the same file overlap.
        assert_eq!(
            verify_copy_file_range(&file, &file, 0, 50, 100),
            Err(LinuxError::EINVAL.into())
        );
        // [0, 100) and [100, 200) are adjacent, not overlapping.
        assert!(verify_copy_file_range(&file, &file, 0, 100, 100).is_ok());
        // The same start offset on the same file overlaps for any positive len.
        assert_eq!(
            verify_copy_file_range(&file, &file, 0, 0, 1),
            Err(LinuxError::EINVAL.into())
        );
        // A zero-length copy never overlaps.
        assert!(verify_copy_file_range(&file, &file, 0, 0, 0).is_ok());
        // The same range on a distinct inode is allowed.
        let other = pseudo_file(&mount, NodeType::RegularFile, "other").expect("file opens");
        assert!(verify_copy_file_range(&file, &other, 0, 0, 100).is_ok());
    }

    #[def_test]
    fn copy_file_range_rejects_bad_mode_and_append_with_ebadf() {
        let mount = test_mount(&CFR_TEST_FS_A);
        let regular = pseudo_file(&mount, NodeType::RegularFile, "in").expect("file opens");
        let write_only = pseudo_file_with(
            &mount,
            NodeType::RegularFile,
            "wo",
            FMode::WRITE,
            OpenFlags::empty(),
        )
        .expect("write-only file opens");
        let read_only = pseudo_file_with(
            &mount,
            NodeType::RegularFile,
            "ro",
            FMode::READ,
            OpenFlags::empty(),
        )
        .expect("read-only file opens");
        let append = pseudo_file_with(
            &mount,
            NodeType::RegularFile,
            "app",
            FMode::READ | FMode::WRITE,
            OpenFlags::APPEND,
        )
        .expect("append file opens");

        // fd_in must be readable.
        assert_eq!(
            verify_copy_file_range(&write_only, &regular, 0, 0, 0x1000),
            Err(LinuxError::EBADF.into())
        );
        // fd_out must be writable.
        assert_eq!(
            verify_copy_file_range(&regular, &read_only, 0, 0, 0x1000),
            Err(LinuxError::EBADF.into())
        );
        // O_APPEND on fd_out is EBADF.
        assert_eq!(
            verify_copy_file_range(&regular, &append, 0, 0, 0x1000),
            Err(LinuxError::EBADF.into())
        );
    }

    #[def_test]
    fn copy_file_range_count_shortens_to_source_eof() {
        // A request fully inside EOF is unchanged.
        assert_eq!(copy_file_range_count(100, 10, 50), 50);
        // A request past EOF is clamped to the remaining bytes.
        assert_eq!(copy_file_range_count(100, 10, 0x1000), 90);
        // A start at or past EOF copies nothing.
        assert_eq!(copy_file_range_count(100, 100, 50), 0);
        assert_eq!(copy_file_range_count(100, 200, 50), 0);
        // An empty source copies nothing.
        assert_eq!(copy_file_range_count(0, 0, 50), 0);
    }
}
