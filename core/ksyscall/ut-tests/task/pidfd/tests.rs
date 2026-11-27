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
    // `pidfd_send_signal` rejects SI_USER; use a queued (negative) code.
    let info = ksignal::SignalInfo::new_user(ksignal::Signo::SIGUSR1, -1, 0);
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
