// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use core::mem::size_of;

use kerrno::KError;
use linux_raw_sys::general::O_RDWR;
use osvm::VirtMutPtr;
use posix_types::{UserConstPtr, k_siginfo};
use unittest::{assert, assert_eq, def_test};
use unittest_support::TestUserBuffer;

use super::{sys_pidfd_getfd, sys_pidfd_send_signal};

fn user_siginfo(buffer: &TestUserBuffer) -> UserConstPtr<k_siginfo> {
    siginfo_with_code(buffer, -1)
}

fn siginfo_with_code(buffer: &TestUserBuffer, code: i32) -> UserConstPtr<k_siginfo> {
    let info = ksignal::SignalInfo::new_user(ksignal::Signo::SIGUSR1, code, 0);
    let pointer = buffer.as_user_ptr::<k_siginfo>();
    pointer.write_vm(k_siginfo::from(info)).expect("write siginfo");
    UserConstPtr::from(pointer.cast_const())
}

#[def_test]
fn pidfd_getfd_rejects_reserved_flags_before_descriptor_lookup() {
    for bit in 0..u32::BITS {
        assert_eq!(
            sys_pidfd_getfd(-1, -1, 1u32 << bit),
            Err(KError::InvalidInput)
        );
    }
    assert_eq!(sys_pidfd_getfd(-1, -1, u32::MAX), Err(KError::InvalidInput));
}

#[def_test(user, serial)]
fn pidfd_send_signal_accepts_an_unreaped_zombie() {
    let target = kprocess::publish_test_zombie(1_950).expect("zombie fixture");
    let file = kprocess::PidFd::new_file(&target, O_RDWR, kprocess::current_cred())
        .expect("pidfd file");
    let fd = kprocess::current_files()
        .add_file(file, true)
        .expect("pidfd installation") as i32;
    let siginfo = TestUserBuffer::new(size_of::<k_siginfo>()).expect("siginfo buffer");

    // Linux discards a signal for a waitable zombie and reports success; the
    // authority comes from the retained leader credential.
    assert_eq!(
        sys_pidfd_send_signal(fd, 0, UserConstPtr::default(), 0),
        Ok(0)
    );
    assert_eq!(
        sys_pidfd_send_signal(
            fd,
            ksignal::Signo::SIGUSR1 as u32,
            user_siginfo(&siginfo),
            0
        ),
        Ok(0)
    );
    assert!(target.is_waitable_zombie());

    // The zombie shortcut must not bypass the permission check.
    let original = kprocess::current_cred();
    kprocess::current_user_thread().commit_creds(kcred::Cred::new(1000, 1000));
    assert_eq!(
        sys_pidfd_send_signal(fd, 0, UserConstPtr::default(), 0),
        Err(KError::OperationNotPermitted)
    );
    assert_eq!(
        sys_pidfd_send_signal(
            fd,
            ksignal::Signo::SIGUSR1 as u32,
            user_siginfo(&siginfo),
            0
        ),
        Err(KError::OperationNotPermitted)
    );
    kprocess::current_user_thread().commit_creds((*original).clone());

    // Reaping drops the retained identity, so the same pidfd is now gone.
    kprocess::wait_reap::assert_reap_zombie_process(&target);
    assert_eq!(
        sys_pidfd_send_signal(fd, 0, UserConstPtr::default(), 0),
        Err(KError::NoSuchProcess)
    );
    assert_eq!(
        sys_pidfd_send_signal(
            fd,
            ksignal::Signo::SIGUSR1 as u32,
            user_siginfo(&siginfo),
            0
        ),
        Err(KError::NoSuchProcess)
    );

    kprocess::current_files().close_file(fd).expect("pidfd close");
}

#[def_test(user, serial)]
fn pidfd_send_signal_synthesizes_a_kill_record_for_null_siginfo() {
    let target = kprocess::publish_test_zombie(1_951).expect("zombie fixture");
    let file = kprocess::PidFd::new_file(&target, O_RDWR, kprocess::current_cred())
        .expect("pidfd file");
    let fd = kprocess::current_files()
        .add_file(file, true)
        .expect("pidfd installation") as i32;

    // Linux `prepare_kill_siginfo()`: a NULL record means a plain `kill(2)`,
    // not an EFAULT. systemd kills every pidfd this way.
    assert_eq!(
        sys_pidfd_send_signal(
            fd,
            ksignal::Signo::SIGKILL as u32,
            UserConstPtr::default(),
            0
        ),
        Ok(0)
    );
    assert!(target.is_waitable_zombie());

    // The synthesized record still goes through the target credential check.
    let original = kprocess::current_cred();
    kprocess::current_user_thread().commit_creds(kcred::Cred::new(1000, 1000));
    assert_eq!(
        sys_pidfd_send_signal(
            fd,
            ksignal::Signo::SIGKILL as u32,
            UserConstPtr::default(),
            0
        ),
        Err(KError::OperationNotPermitted)
    );
    kprocess::current_user_thread().commit_creds((*original).clone());

    kprocess::wait_reap::assert_reap_zombie_process(&target);
    kprocess::current_files().close_file(fd).expect("pidfd close");
}

#[def_test(user, serial)]
fn pidfd_send_signal_rejects_a_siginfo_for_another_signal() {
    let target = kprocess::publish_test_zombie(1_952).expect("zombie fixture");
    let file = kprocess::PidFd::new_file(&target, O_RDWR, kprocess::current_cred())
        .expect("pidfd file");
    let fd = kprocess::current_files()
        .add_file(file, true)
        .expect("pidfd installation") as i32;
    let siginfo = TestUserBuffer::new(size_of::<k_siginfo>()).expect("siginfo buffer");

    // The record names SIGUSR1; Linux requires it to match the `sig` argument.
    assert_eq!(
        sys_pidfd_send_signal(
            fd,
            ksignal::Signo::SIGUSR2 as u32,
            user_siginfo(&siginfo),
            0
        ),
        Err(KError::InvalidInput)
    );
    assert!(target.is_waitable_zombie());

    kprocess::wait_reap::assert_reap_zombie_process(&target);
    kprocess::current_files().close_file(fd).expect("pidfd close");
}

/// The synthesized record reports the sender like Linux `prepare_kill_siginfo`.
#[def_test(user, serial)]
fn pidfd_send_signal_null_siginfo_names_the_sender() {
    // A non-root credential proves the UID comes from the sender and not from
    // the zero-initialized union arm.
    let original = kprocess::current_cred();
    kprocess::current_user_thread().commit_creds(kcred::Cred::new(1000, 1000));
    let info = crate::task::signal::make_pidfd_signal_info(
        1_953,
        ksignal::Signo::SIGKILL as u32,
        UserConstPtr::default(),
    );
    kprocess::current_user_thread().commit_creds((*original).clone());

    let info = info
        .expect("synthesized record")
        .expect("nonzero signal carries a record");
    assert_eq!(info.signo(), ksignal::Signo::SIGKILL);
    assert_eq!(info.code(), linux_raw_sys::general::SI_USER as i32);
    assert_eq!(info.sender_uid(), 1000);
}

/// A kernel or `SI_TKILL` sender claim is only valid from the target's own
/// group leader, not from the test thread that targets another process.
#[def_test(user, serial)]
fn pidfd_send_signal_rejects_a_kernel_siginfo_for_another_process() {
    let target = kprocess::publish_test_zombie(1_954).expect("zombie fixture");
    let file = kprocess::PidFd::new_file(&target, O_RDWR, kprocess::current_cred())
        .expect("pidfd file");
    let fd = kprocess::current_files()
        .add_file(file, true)
        .expect("pidfd installation") as i32;
    let siginfo = TestUserBuffer::new(size_of::<k_siginfo>()).expect("siginfo buffer");

    // `si_code == SI_USER` claims a plain kill from this thread, which is not
    // the leader of the target process.
    assert_eq!(
        sys_pidfd_send_signal(
            fd,
            ksignal::Signo::SIGUSR1 as u32,
            siginfo_with_code(&siginfo, linux_raw_sys::general::SI_USER as i32),
            0
        ),
        Err(KError::OperationNotPermitted)
    );
    assert!(target.is_waitable_zombie());

    kprocess::wait_reap::assert_reap_zombie_process(&target);
    kprocess::current_files().close_file(fd).expect("pidfd close");
}

/// Signal zero still copies and validates a supplied record before it becomes
/// a permission-only probe.
#[def_test(user, serial)]
fn pidfd_send_signal_signal_zero_validates_a_supplied_siginfo() {
    let target = kprocess::publish_test_zombie(1_955).expect("zombie fixture");
    let file = kprocess::PidFd::new_file(&target, O_RDWR, kprocess::current_cred())
        .expect("pidfd file");
    let fd = kprocess::current_files()
        .add_file(file, true)
        .expect("pidfd installation") as i32;
    let siginfo = TestUserBuffer::new(size_of::<k_siginfo>()).expect("siginfo buffer");

    // The record names SIGUSR1 while the call names signal zero.
    assert_eq!(
        sys_pidfd_send_signal(fd, 0, user_siginfo(&siginfo), 0),
        Err(KError::InvalidInput)
    );
    assert!(target.is_waitable_zombie());

    // A record that passes the signal-number check still obeys the sender
    // rule: SI_USER is a kernel-originated claim this thread may not make for
    // another process. Patching `si_signo` to zero makes the record match the
    // zero `sig` argument.
    let record = siginfo_with_code(&siginfo, linux_raw_sys::general::SI_USER as i32);
    siginfo
        .as_user_ptr::<u32>()
        .write_vm(0)
        .expect("zero si_signo");
    assert_eq!(
        sys_pidfd_send_signal(fd, 0, record, 0),
        Err(KError::OperationNotPermitted)
    );

    // A NULL record stays a plain probe.
    assert_eq!(
        sys_pidfd_send_signal(fd, 0, UserConstPtr::default(), 0),
        Ok(0)
    );

    kprocess::wait_reap::assert_reap_zombie_process(&target);
    kprocess::current_files().close_file(fd).expect("pidfd close");
}
