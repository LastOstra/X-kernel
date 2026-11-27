// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Integration coverage for zero-signal probes and checked signal rejection.

use kerrno::KError;
use linux_raw_sys::general::SI_TKILL;
use osvm::VirtMutPtr;
use posix_types::{UserConstPtr, k_siginfo};
use unittest::{assert, def_test};
use unittest_support::TestUserBuffer;

use super::{make_queue_signal_info, make_siginfo};

#[def_test]
fn test_zero_signal_preserves_probe_paths() {
    assert!(matches!(make_siginfo(0, SI_TKILL), Ok(None)));
    assert!(matches!(
        make_queue_signal_info(1, 0, UserConstPtr::default()),
        Ok(None)
    ));
}

#[def_test]
fn test_invalid_signal_rejected_before_current_or_usercopy() {
    for raw in [65_u32, 255, 256, 257, 320, 65_537, u32::MAX - 254, u32::MAX] {
        assert!(matches!(
            make_siginfo(raw, SI_TKILL),
            Err(KError::InvalidInput)
        ));
        assert!(matches!(
            make_queue_signal_info(1, raw, UserConstPtr::default()),
            Err(KError::InvalidInput)
        ));
    }
}

/// A kernel-originated or `SI_TKILL` record may only claim the caller as its
/// sender. Each syscall supplies the identity Linux compares with the caller's
/// TID: the target thread for `rt_tgsigqueueinfo`, the pid argument for
/// `rt_sigqueueinfo`, and the thread-group ID for a pidfd.
#[def_test(user, serial)]
fn queued_kernel_siginfo_is_reserved_for_self_targets() {
    let buffer = TestUserBuffer::new(core::mem::size_of::<k_siginfo>()).expect("siginfo buffer");
    let info = ksignal::SignalInfo::new_user(
        ksignal::Signo::SIGUSR1,
        linux_raw_sys::general::SI_USER as _,
        0,
    );
    buffer
        .as_user_ptr::<k_siginfo>()
        .write_vm(k_siginfo::from(info))
        .expect("write siginfo");
    let sig = UserConstPtr::from(buffer.as_user_ptr::<k_siginfo>().cast_const());
    let own_tid = kprocess::current_user_thread().tid();

    assert!(matches!(
        make_queue_signal_info(own_tid, ksignal::Signo::SIGUSR1 as u32, sig),
        Ok(Some(_))
    ));
    assert!(matches!(
        make_queue_signal_info(own_tid.wrapping_add(1), ksignal::Signo::SIGUSR1 as u32, sig),
        Err(KError::OperationNotPermitted)
    ));
}

/// The `rt_tgsigqueueinfo` wiring hands the sender rule the target *thread*.
/// Passing the thread-group ID instead would let a leader queue a
/// kernel-code record to a sibling thread.
#[def_test(user, serial)]
fn tgsigqueueinfo_self_target_uses_the_thread_identity() {
    let buffer = TestUserBuffer::new(core::mem::size_of::<k_siginfo>()).expect("siginfo buffer");
    let info = ksignal::SignalInfo::new_user(
        ksignal::Signo::SIGUSR1,
        linux_raw_sys::general::SI_USER as _,
        0,
    );
    buffer
        .as_user_ptr::<k_siginfo>()
        .write_vm(k_siginfo::from(info))
        .expect("write siginfo");
    let sig = UserConstPtr::from(buffer.as_user_ptr::<k_siginfo>().cast_const());
    let current = kprocess::current_user_thread();
    let own_pid = current.pid();
    let own_tid = current.tid();

    // The record names another thread of the caller's group. The sender rule
    // answers `EPERM`; comparing the group ID instead would answer `ESRCH`
    // from the target lookup that follows.
    assert!(matches!(
        super::sys_rt_tgsigqueueinfo(
            own_pid,
            own_tid.wrapping_add(1),
            ksignal::Signo::SIGUSR1 as u32,
            sig
        ),
        Err(KError::OperationNotPermitted)
    ));

    // A signal-zero probe aimed at the calling thread itself is accepted and
    // queues nothing.
    assert!(matches!(
        super::sys_rt_tgsigqueueinfo(own_pid, own_tid, 0, UserConstPtr::default()),
        Ok(0)
    ));
}
