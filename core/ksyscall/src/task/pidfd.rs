// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Process file descriptor syscalls.

use kerrno::{KError, KResult};
use kprocess::PidFd;
use linux_raw_sys::general::O_RDWR;
use posix_types::{UserConstPtr, k_siginfo};

use super::make_pidfd_signal_info;

/// Create a process file descriptor for the specified process.
pub(crate) fn sys_pidfd_open(pid: u32, flags: u32) -> KResult<isize> {
    debug!("sys_pidfd_open <= pid: {pid}, flags: {flags}");

    if flags != 0 {
        return Err(KError::InvalidInput);
    }

    let process = kprocess::pidfd::open_target_process(pid)?;
    kprocess::current_files()
        .add_file(
            PidFd::new_file(&process, O_RDWR, kprocess::current_cred())?,
            true,
        )
        .map(|fd| fd as _)
}

/// Duplicate a file descriptor from another process using its pidfd.
pub(crate) fn sys_pidfd_getfd(pidfd: i32, target_fd: i32, flags: u32) -> KResult<isize> {
    debug!("sys_pidfd_getfd <= pidfd: {pidfd}, target_fd: {target_fd}, flags: {flags}");

    if flags != 0 {
        return Err(KError::InvalidInput);
    }

    let pidfd_file = kprocess::current_files().get_file(pidfd)?;
    let pidfd = PidFd::from_file(&pidfd_file)?;
    pidfd.check_getfd_access()?;
    let file = pidfd.get_file(target_fd)?;
    kprocess::current_files()
        .add_file(file, true)
        .map(|fd| fd as isize)
}

/// Send a signal to the process referenced by the pidfd.
pub(crate) fn sys_pidfd_send_signal(
    pidfd: i32,
    signo: u32,
    sig: UserConstPtr<k_siginfo>,
    flags: u32,
) -> KResult<isize> {
    if flags != 0 {
        return Err(KError::InvalidInput);
    }

    let pidfd_file = kprocess::current_files().get_file(pidfd)?;
    let pidfd = PidFd::from_file(&pidfd_file)?;
    // Linux `pidfd_send_signal()` targets a task that still exists, including
    // a waitable zombie; only a reaped identity is `ESRCH`. Do not use the
    // live-only gate here: the retained leader credential authorizes the
    // zombie, and the shared delivery helper discards the signal.
    let process = pidfd.process().clone();
    let pid = process.pid();

    let sig = make_pidfd_signal_info(pid, signo, sig)?;
    let signo = sig.as_ref().map(ksignal::SignalInfo::signo);
    kprocess::process_signals::check_process_ref_signal(&process, signo)?;
    kprocess::process_signals::send_to_process_ref(&process, sig)?;
    Ok(0)
}

unittest::path_mod_test!(tests, "../../ut-tests/task/pidfd/tests.rs");
