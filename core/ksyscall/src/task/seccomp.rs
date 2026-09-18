// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! `seccomp(2)` syscall: strict mode, filter loading, action queries.

use alloc::sync::Arc;
use core::mem::MaybeUninit;

use kerrno::{KError, KResult, LinuxError};
use kprocess::{AsThread, current_user_thread};
use kseccomp::{SeccompFilter, SeccompFilterError};
use linux_raw_sys::ptrace::{
    SECCOMP_FILTER_FLAG_LOG, SECCOMP_FILTER_FLAG_SPEC_ALLOW, SECCOMP_FILTER_FLAG_TSYNC,
    SECCOMP_FILTER_FLAG_TSYNC_ESRCH, SECCOMP_GET_ACTION_AVAIL, SECCOMP_GET_NOTIF_SIZES,
    SECCOMP_RET_ALLOW, SECCOMP_RET_ERRNO, SECCOMP_RET_KILL_PROCESS, SECCOMP_RET_KILL_THREAD,
    SECCOMP_RET_LOG, SECCOMP_RET_TRACE, SECCOMP_RET_TRAP, SECCOMP_RET_USER_NOTIF,
    SECCOMP_SET_MODE_FILTER, SECCOMP_SET_MODE_STRICT, sock_filter, sock_fprog,
};
use posix_types::UserConstPtr;

/// Bitmask of `seccomp` flags accepted by [`sys_seccomp`].
///
/// Linux rejects every flag outside this whitelist with `EINVAL` rather
/// than silently ignoring it. `TSYNC_ESRCH` is accepted functionally even
/// though thread-group synchronization currently targets live threads
/// (the ESRCH nuance applies when the caller's own thread group is not
/// found, which cannot arise for the invoking thread).
const SECCOMP_ALLOWED_FLAGS: u32 = SECCOMP_FILTER_FLAG_TSYNC
    | SECCOMP_FILTER_FLAG_TSYNC_ESRCH
    | SECCOMP_FILTER_FLAG_LOG
    | SECCOMP_FILTER_FLAG_SPEC_ALLOW;

/// `seccomp(2)` entry point.
///
/// # Errors
///
/// Returns `EINVAL` for unsupported operations/flags or a malformed
/// program, `EFAULT` when the `sock_fprog` or instruction array is
/// unreadable, `EPERM` when the caller is not privileged and has not set
/// `PR_SET_NO_NEW_PRIVS`, and `ENOSYS` for operations this kernel does not
/// implement (e.g. user notifications).
pub fn sys_seccomp(op: u32, flags: u32, args: *const ()) -> KResult<isize> {
    match op {
        SECCOMP_SET_MODE_STRICT => set_strict(flags),
        SECCOMP_SET_MODE_FILTER => set_filter(flags, args),
        SECCOMP_GET_ACTION_AVAIL => get_action_avail(flags, args),
        SECCOMP_GET_NOTIF_SIZES => Err(KError::from(LinuxError::ENOSYS)),
        _ => Err(KError::InvalidInput),
    }
}

fn set_strict(flags: u32) -> KResult<isize> {
    if flags != 0 {
        return Err(KError::InvalidInput);
    }
    // Installing any seccomp mode permanently narrows what a task may do;
    // Linux requires either CAP_SYS_ADMIN or an active no-new-privileges
    // flag before accepting the request.
    if !current_user_thread().no_new_privileges() && !current_cred_privileged() {
        return Err(KError::from(LinuxError::EPERM));
    }
    current_user_thread().seccomp().set_strict();
    Ok(0)
}

fn set_filter(flags: u32, args: *const ()) -> KResult<isize> {
    if flags & !SECCOMP_ALLOWED_FLAGS != 0 {
        return Err(KError::InvalidInput);
    }
    // Filter install can only restrict; the same privilege gate as strict.
    if !current_user_thread().no_new_privileges() && !current_cred_privileged() {
        return Err(KError::from(LinuxError::EPERM));
    }
    if args.is_null() {
        return Err(KError::InvalidInput);
    }

    let fprog = read_sock_fprog(args)?;
    let len = fprog.len as usize;
    let filter_ptr = fprog.filter as *const sock_filter;

    // Bound the length before allocating; Linux caps filters at
    // `BPF_MAXINSNS`, and a huge len would otherwise cause a spurious
    // allocation.
    if len > kseccomp::BPF_MAXINSNS {
        return Err(KError::InvalidInput);
    }
    let instructions = if len == 0 {
        alloc::vec::Vec::new()
    } else {
        // Read the instruction array through the same byte-copy path used by
        // clone3 (the `sock_filter` type is not `UserRead`).
        let mut instructions = alloc::vec::Vec::with_capacity(len);
        for i in 0..len {
            let mut insn = MaybeUninit::<sock_filter>::uninit();
            // SAFETY: `insn` is a plain `#[repr(C)]` struct of integer fields
            // whose byte image is fully initialized by the `read_vm_bytes` copy
            // below; viewing it as writable bytes is sound for that in-place copy.
            let dst = unsafe {
                core::slice::from_raw_parts_mut(
                    insn.as_mut_ptr().cast::<MaybeUninit<u8>>(),
                    core::mem::size_of::<sock_filter>(),
                )
            };
            // SAFETY: `i < len` and the user program length was validated by
            // `kseccomp` before allocation; each `sock_filter` is 8 bytes, so
            // the address `filter_ptr + i` stays within the caller's buffer.
            let addr = unsafe { filter_ptr.add(i) } as *const u8;
            osvm::read_vm_bytes(addr, dst)?;
            // SAFETY: `sock_filter` is a plain `#[repr(C)]` struct of integer
            // fields whose byte image was fully copied above.
            instructions.push(unsafe { insn.assume_init() });
        }
        instructions
    };

    let filter = match SeccompFilter::new(instructions) {
        Ok(filter) => Arc::new(filter),
        Err(SeccompFilterError::EmptyProgram) => return Err(KError::InvalidInput),
        Err(SeccompFilterError::TooManyInstructions) => return Err(KError::InvalidInput),
    };

    let thread = current_user_thread();
    thread.seccomp().append_filter(filter);

    if flags & SECCOMP_FILTER_FLAG_TSYNC != 0 {
        sync_to_thread_group(&thread);
    }

    Ok(0)
}

fn current_cred_privileged() -> bool {
    kprocess::current_cred().is_privileged()
}

/// Copies a user-supplied `sock_fprog` header (2-byte `len` + 8-byte
/// pointer) through the raw byte path, matching how user structs that are
/// not `UserRead` are marshalled elsewhere in the syscall layer.
fn read_sock_fprog(args: *const ()) -> KResult<sock_fprog> {
    let mut fprog = sock_fprog {
        len: 0,
        filter: core::ptr::null_mut(),
    };
    // SAFETY: `fprog` is a plain `#[repr(C)]` struct of scalar fields whose
    // byte image is fully initialized by the `read_vm_bytes` copy below;
    // viewing its storage as writable `MaybeUninit<u8>` is sound for that
    // in-place copy.
    let dst = unsafe {
        core::slice::from_raw_parts_mut(
            (&mut fprog as *mut sock_fprog).cast::<MaybeUninit<u8>>(),
            core::mem::size_of::<sock_fprog>(),
        )
    };
    osvm::read_vm_bytes(args as *const u8, dst)?;
    Ok(fprog)
}

/// Applies the caller's seccomp context to every published sibling thread
/// in the same process (Linux `SECCOMP_FILTER_FLAG_TSYNC`).
fn sync_to_thread_group(caller: &kprocess::CurrentThread) {
    let process = caller.process();
    for task in kprocess::scheduler::process_tasks(process.as_ref()) {
        let thread = task.as_thread();
        if thread.tid() != caller.tid() {
            thread.seccomp().inherit_from(caller.seccomp());
        }
    }
}

/// Implements `SECCOMP_GET_ACTION_AVAIL`: reports whether the kernel
/// recognizes and can execute an action constant.
///
/// Linux accepts `ALLOW`, `KILL_THREAD`, `KILL_PROCESS`, `TRAP`, `ERRNO`,
/// `LOG`, `TRACE` and `USER_NOTIF`. Actions this kernel cannot execute
/// (`TRACE`, `USER_NOTIF`) return `ENOSYS`, and anything outside the set
/// returns `EINVAL`, mirroring the `seccomp_get_action_avail` behavior.
fn get_action_avail(flags: u32, args: *const ()) -> KResult<isize> {
    if flags != 0 || args.is_null() {
        return Err(KError::InvalidInput);
    }
    let action = UserConstPtr::<u32>::from(args as *const u32).read_vm()?;

    let executable = matches!(
        action,
        SECCOMP_RET_ALLOW
            | SECCOMP_RET_KILL_THREAD
            | SECCOMP_RET_KILL_PROCESS
            | SECCOMP_RET_TRAP
            | SECCOMP_RET_ERRNO
            | SECCOMP_RET_LOG
    );
    if executable {
        return Ok(0);
    }
    let recognized = matches!(action, SECCOMP_RET_TRACE | SECCOMP_RET_USER_NOTIF);
    if recognized {
        return Err(KError::from(LinuxError::ENOSYS));
    }
    Err(KError::InvalidInput)
}
