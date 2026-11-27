// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use core::sync::atomic::Ordering;

use kerrno::KError;
use unittest::{assert, assert_eq, def_test};

use super::{ENABLED, Mailbox};

fn callback() {}

#[def_test]
fn requests_coalesce_and_are_consumed_once() {
    let mailbox = Mailbox::new();
    assert_eq!(mailbox.publish(0), Err(KError::BadState));
    assert!(mailbox.activate(callback).is_ok());
    assert_eq!(mailbox.activate(callback), Err(KError::AlreadyExists));
    assert!(
        mailbox
            .publish(mailbox.state.load(Ordering::Acquire))
            .is_ok()
    );
    assert!(
        mailbox
            .publish(mailbox.state.load(Ordering::Acquire))
            .is_ok()
    );
    assert!(mailbox.take_pending());
    assert!(!mailbox.take_pending());
}

#[def_test]
fn shutdown_discards_pending_and_rejects_an_old_registration() {
    let mailbox = Mailbox::new();
    assert!(mailbox.activate(callback).is_ok());
    let old = mailbox.state.load(Ordering::Acquire);
    assert!(mailbox.publish(old).is_ok());
    mailbox.deactivate();
    assert!(!mailbox.take_pending());
    assert_eq!(mailbox.state.load(Ordering::Acquire) & ENABLED, 0);
    assert!(mailbox.activate(callback).is_ok());
    assert_eq!(mailbox.publish(old), Err(KError::ResourceBusy));
    assert!(!mailbox.take_pending());
    assert!(
        mailbox
            .publish(mailbox.state.load(Ordering::Acquire))
            .is_ok()
    );
    assert!(mailbox.take_pending());
}
