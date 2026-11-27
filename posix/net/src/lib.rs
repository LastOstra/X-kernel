// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! POSIX network syscall implementations.
//!
//! Guest regression sources live in `ut-tests/` (cmsg, net_ioctl, opt and
//! socket). Their original modules mount them with `unittest::path_mod_test!`;
//! `#[def_test]` cases run through the configured `make unittest` kernel.

#![no_std]

extern crate alloc;

#[macro_use]
extern crate klogger;

mod addr;
mod cmsg;
mod io;
mod legacy_iptables;
mod name;
mod net_ioctl;
mod opt;
mod socket;

/// Checks a network capability in the current network namespace's owner.
///
/// Without a current user process (kernel task context) this falls back to
/// Linux `capable()`, which is scoped to the initial user namespace.
pub(crate) fn net_capable(cred: &kcred::Cred, cap: u32) -> bool {
    kprocess::try_current_user_process()
        .and_then(|process| process.net_ns().ok())
        .map_or_else(
            || cred.has_cap(cap),
            |namespace| net_capable_in(namespace.owner(), cred, cap),
        )
}

/// Linux `ns_capable(net->user_ns, cap)`: `cred` must hold `cap` over the
/// namespace that owns the network namespace.
pub(crate) fn net_capable_in(owner: &kcred::UserNamespace, cred: &kcred::Cred, cap: u32) -> bool {
    cred.has_cap_in(owner, cap)
}

pub use self::{
    io::{sys_recvfrom, sys_recvmmsg, sys_recvmsg, sys_sendmmsg, sys_sendmsg, sys_sendto},
    name::{sys_getpeername, sys_getsockname},
    net_ioctl::handle_net_ioctl,
    opt::{sys_getsockopt, sys_setsockopt},
    socket::{
        sys_accept, sys_accept4, sys_bind, sys_connect, sys_listen, sys_shutdown, sys_socket,
        sys_socketpair,
    },
};
