// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! seccomp return-value interpretation and decision precedence.
//!
//! A classic-BPF filter returns a 32-bit `SECCOMP_RET_*` value. This
//! module decodes the raw return value into a labeled [`Action`],
//! interprets an action's precedence (Linux `seccomp_run_filters` picks
//! the highest-precedence action among all chained filters), and exposes
//! the [`Decision`] type that ksyscall applies at syscall entry.

/// Killed the whole process (Linux `SECCOMP_RET_KILL_PROCESS`).
pub const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
/// Killed the calling thread (Linux `SECCOMP_RET_KILL_THREAD`).
pub const SECCOMP_RET_KILL_THREAD: u32 = 0x0000_0000;
/// Delivered `SIGSYS` with a user callback (`SECCOMP_RET_TRAP`).
pub const SECCOMP_RET_TRAP: u32 = 0x0003_0000;
/// Returned an errno from the syscall (`SECCOMP_RET_ERRNO`).
pub const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
/// User notification (`SECCOMP_RET_USER_NOTIF`).
pub const SECCOMP_RET_USER_NOTIF: u32 = 0x7fc0_0000;
/// Trace attachment (`SECCOMP_RET_TRACE`).
pub const SECCOMP_RET_TRACE: u32 = 0x7ff0_0000;
/// Allow with logging (`SECCOMP_RET_LOG`).
pub const SECCOMP_RET_LOG: u32 = 0x7ffc_0000;
/// Allow the syscall (`SECCOMP_RET_ALLOW`).
pub const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
/// Mask for the action part only.
pub const SECCOMP_RET_ACTION: u32 = 0x7fff_0000;
/// Mask for the action + the top bit (catches `KILL_PROCESS`).
pub const SECCOMP_RET_ACTION_FULL: u32 = 0xffff_0000;
/// Mask for the errno/data payload of an action.
pub const SECCOMP_RET_DATA: u32 = 0x0000_ffff;

/// The labeled interpretation of a raw `SECCOMP_RET_*` value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Allow the syscall.
    Allow,
    /// Return the given errno.
    Errno(u32),
    /// Kill the whole process.
    KillProcess,
    /// Kill only the calling thread.
    KillThread,
    /// Request a userspace notification (unimplemented).
    UserNotif,
    /// Trace with a tracer (unimplemented).
    Trace,
    /// Log and allow.
    Log,
    /// Unknown / malformed action.
    Unknown,
}

impl Action {
    /// Decodes a raw `SECCOMP_RET_*` value into an [`Action`].
    pub fn from_ret(ret: u32) -> Self {
        // `KILL_PROCESS` sits above the `SECCOMP_RET_ACTION` mask, so the
        // full-width comparison must win before the masked comparison.
        let action = ret & SECCOMP_RET_ACTION;
        let full = ret & SECCOMP_RET_ACTION_FULL;
        match full {
            SECCOMP_RET_KILL_PROCESS => Action::KillProcess,
            SECCOMP_RET_KILL_THREAD => Action::KillThread,
            SECCOMP_RET_TRAP => Action::Unknown,
            SECCOMP_RET_USER_NOTIF => Action::UserNotif,
            SECCOMP_RET_TRACE => Action::Trace,
            SECCOMP_RET_LOG => Action::Log,
            v if v == SECCOMP_RET_ERRNO => Action::Errno(ret & SECCOMP_RET_DATA),
            v if v == SECCOMP_RET_ALLOW => Action::Allow,
            // Fallbacks against the masked value: LOG and ALLOW both carry
            // their full value below the mask, but keep this arm explicit
            // for errno variants that embed data in the low 16 bits.
            v if v == SECCOMP_RET_ERRNO && action == SECCOMP_RET_ERRNO => {
                Action::Errno(ret & SECCOMP_RET_DATA)
            }
            _ => {
                if action == SECCOMP_RET_ALLOW {
                    Action::Allow
                } else {
                    Action::Unknown
                }
            }
        }
    }

    /// When multiple chained filters disagree, Linux keeps the action with
    /// the highest precedence. Returns `None` only for [`Action::Unknown`].
    pub fn precedence(self) -> Option<u8> {
        Some(match self {
            Action::KillProcess => 0,
            Action::KillThread => 1,
            Action::Unknown => return None,
            Action::Errno(_) => 2,
            Action::UserNotif => 3,
            Action::Trace => 4,
            Action::Log => 5,
            Action::Allow => 6,
        })
    }
}

/// The final decision a syscall must take, derived from a whole filter
/// chain. Anything stricter than "allow" carries the payload of the
/// highest-precedence filter result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    /// The syscall is allowed.
    Allow,
    /// A filter requested a concrete errno.
    Errno(u32),
    /// A filter requested the process be killed with `SIGSYS`.
    KillProcess,
    /// A filter requested the calling thread be killed with `SIGSYS`.
    KillThread,
    /// A filter requested a user-space notification.
    UserNotif,
    /// A filter requested a tracer (not supported).
    Trace,
    /// The action constant is not recognized.
    Unsupported,
}

/// Computes the single highest-precedence decision from all filter
/// results. Empty input is treated as `allow` (no constraint).
pub fn highest_priority(results: &[Action]) -> Decision {
    let mut best: Option<Decision> = None;
    let mut best_prec: u8 = u8::MAX;
    for result in results {
        let Some(prec) = result.precedence() else {
            continue;
        };
        if prec < best_prec {
            best_prec = prec;
            best = Some(match result {
                Action::Allow => Decision::Allow,
                Action::Errno(e) => Decision::Errno(*e),
                Action::KillProcess => Decision::KillProcess,
                Action::KillThread => Decision::KillThread,
                Action::UserNotif => Decision::UserNotif,
                Action::Trace => Decision::Trace,
                _ => Decision::Unsupported,
            });
        }
    }
    best.unwrap_or(Decision::Allow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_decoding() {
        assert_eq!(Action::from_ret(SECCOMP_RET_ALLOW), Action::Allow);
        assert_eq!(
            Action::from_ret(SECCOMP_RET_KILL_PROCESS),
            Action::KillProcess
        );
        assert_eq!(
            Action::from_ret(SECCOMP_RET_KILL_THREAD),
            Action::KillThread
        );
        assert_eq!(Action::from_ret(SECCOMP_RET_ERRNO | 3), Action::Errno(3));
        assert_eq!(Action::from_ret(SECCOMP_RET_LOG), Action::Log);
        assert_eq!(Action::from_ret(SECCOMP_RET_USER_NOTIF), Action::UserNotif);
        assert_eq!(Action::from_ret(SECCOMP_RET_TRACE), Action::Trace);
    }

    #[test]
    fn errno_data_masked() {
        assert_eq!(
            Action::from_ret(SECCOMP_RET_ERRNO | 0xabcd),
            Action::Errno(0xabcd)
        );
    }

    #[test]
    fn precedence_order_is_stable() {
        assert!(Action::KillProcess.precedence() < Action::KillThread.precedence());
        assert!(Action::KillThread.precedence() < Action::Errno(0).precedence());
        assert!(Action::Errno(0).precedence() < Action::Log.precedence());
        assert!(Action::Log.precedence() < Action::Allow.precedence());
    }

    #[test]
    fn highest_priority_wins() {
        let results = [Action::Allow, Action::Errno(5), Action::KillThread];
        assert_eq!(highest_priority(&results), Decision::KillThread);

        let results = [Action::KillProcess, Action::Errno(5)];
        assert_eq!(highest_priority(&results), Decision::KillProcess);

        let results = [Action::Allow, Action::Allow];
        assert_eq!(highest_priority(&results), Decision::Allow);

        assert_eq!(highest_priority(&[]), Decision::Allow);
    }
}
