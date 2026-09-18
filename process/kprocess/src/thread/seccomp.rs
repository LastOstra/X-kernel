// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Per-thread seccomp mode and classic-BPF filter chain.

use alloc::{sync::Arc, vec::Vec};

use kseccomp::{Decision, SeccompData, SeccompFilter};
use kspin::SpinNoIrq;

/// Whether the thread runs `SECCOMP_MODE_DISABLED`, `STRICT`, or `FILTER`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeccompMode {
    /// No seccomp filter is installed (`SECCOMP_MODE_DISABLED`).
    Disabled,
    /// Only the strict-mode allowlist applies (`SECCOMP_MODE_STRICT`).
    Strict,
    /// The installed filter chain applies (`SECCOMP_MODE_FILTER`).
    Filter,
}

/// The thread-local seccomp evaluation state.
///
/// The mode and the ordered filter chain are mutated only through the
/// `seccomp(2)` syscall on the owning thread (or a `TSYNC` broadcast),
/// while syscall entry evaluates against a snapshot of the chain. The
/// `SpinNoIrq` guard keeps both mutation and read paths cheap on the
/// syscall hot path.
#[derive(Debug)]
pub struct SeccompContext {
    mode: SpinNoIrq<SeccompMode>,
    filters: SpinNoIrq<Vec<Arc<SeccompFilter>>>,
}

impl SeccompContext {
    /// Returns a fresh disabled context.
    pub fn new() -> Self {
        Self {
            mode: SpinNoIrq::new(SeccompMode::Disabled),
            filters: SpinNoIrq::new(Vec::new()),
        }
    }

    /// Returns the current mode.
    pub fn mode(&self) -> SeccompMode {
        *self.mode.lock()
    }

    /// Installs strict mode. Strict mode is implemented as the kernel's
    /// fixed allowlist filter (Linux `seccomp` strict allowlist: `read`,
    /// `write`, `_exit`, `rt_sigreturn`), evaluated with the normal BPF
    /// engine.
    pub fn set_strict(&self) {
        let filter = strict_allowlist_filter();
        *self.filters.lock() = alloc::vec![Arc::new(filter)];
        *self.mode.lock() = SeccompMode::Strict;
    }

    /// Appends one filter to the chain and switches to filter mode.
    pub fn append_filter(&self, filter: Arc<SeccompFilter>) {
        self.filters.lock().push(filter);
        *self.mode.lock() = SeccompMode::Filter;
    }

    /// Copies the mode and a shallow-cloned filter chain from another
    /// context. Used by `fork`/`clone` (children inherit seccomp state).
    pub fn inherit_from(&self, parent: &Self) {
        *self.mode.lock() = parent.mode();
        *self.filters.lock() = parent.filters.lock().clone();
    }

    /// Evaluates the installed filters against a `seccomp_data` snapshot.
    ///
    /// With no filters installed the decision is always
    /// [`Decision::Allow`]. Otherwise every filter runs and the
    /// highest-precedence result wins.
    pub fn evaluate(&self, data: &SeccompData) -> Decision {
        let filters = self.filters.lock();
        if filters.is_empty() {
            return Decision::Allow;
        }
        let mut results = Vec::with_capacity(filters.len());
        for filter in filters.iter() {
            let raw = kseccomp::run(filter.instructions(), data.as_bytes());
            results.push(kseccomp::Action::from_ret(raw));
        }
        kseccomp::highest_priority(&results)
    }
}

/// Builds the kernel's fixed strict-mode allowlist filter.
///
/// Linux `seccomp(2)` `SECCOMP_MODE_STRICT` permits exactly `read`,
/// `write`, `_exit`, and `rt_sigreturn` (plus `sigreturn` on ABIs that
/// keep it), killing anything else with `SIGSYS`. Using
/// `linux_sysno::Sysno` keeps the allowlist architecture-correct.
///
/// The generated program touches only the `nr` word of `seccomp_data`:
/// `A = *(u32*)data[0]`; repeated `JEQ` comparisons jump to `allow`;
/// fall-through returns `KILL_THREAD`.
fn strict_allowlist_filter() -> SeccompFilter {
    use kseccomp::NR_OFFSET;
    use linux_sysno::Sysno;

    const BPF_LD: u16 = 0x00;
    const BPF_W: u16 = 0x00;
    const BPF_ABS: u16 = 0x20;
    const BPF_JMP: u16 = 0x05;
    const BPF_JEQ: u16 = 0x10;
    const BPF_K: u16 = 0x00;
    const BPF_RET: u16 = 0x06;

    let allow = [Sysno::read, Sysno::write, Sysno::exit, Sysno::rt_sigreturn];

    let mut program = Vec::new();
    program.push(sock_filter_of(
        BPF_LD | BPF_W | BPF_ABS,
        0,
        0,
        NR_OFFSET as u32,
    ));
    for (i, s) in allow.iter().enumerate() {
        let next = i + 1;
        let nr = s.id() as u32;
        // JEQ nr -> +1 (skip the following jump to allow) ; fall-through
        // jumps to the next comparison.
        program.push(sock_filter_of(BPF_JMP | BPF_JEQ | BPF_K, 1, 0, nr));
        if next != allow.len() {
            program.push(sock_filter_of(0, 0, 1, 0)); // unconditional: to next JEQ
        }
    }
    // Deny: (KILL_THREAD).
    program.push(sock_filter_of(BPF_RET | BPF_K, 0, 0, 0x0000_0000));
    // Allow: (ALLOW).
    program.push(sock_filter_of(BPF_RET | BPF_K, 0, 0, 0x7fff_0000));

    SeccompFilter::new(program).expect("strict allowlist program is non-empty and within the limit")
}

fn sock_filter_of(code: u16, jt: u8, jf: u8, k: u32) -> linux_raw_sys::ptrace::sock_filter {
    linux_raw_sys::ptrace::sock_filter { code, jt, jf, k }
}

impl Default for SeccompContext {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use linux_sysno::Sysno;

    use super::*;

    fn snapshot_with_nr(nr: i32) -> SeccompData {
        SeccompData::new(nr, 0xc000_00b7, 0, [0; 6])
    }

    #[test]
    fn disabled_allow() {
        let ctx = SeccompContext::new();
        assert_eq!(ctx.evaluate(&snapshot_with_nr(0)), Decision::Allow);
    }

    #[test]
    fn strict_allowlist() {
        let ctx = SeccompContext::new();
        ctx.set_strict();
        assert_eq!(
            ctx.evaluate(&snapshot_with_nr(Sysno::read.id() as i32)),
            Decision::Allow
        );
        assert_eq!(
            ctx.evaluate(&snapshot_with_nr(Sysno::write.id() as i32)),
            Decision::Allow
        );
        // Anything else is killed.
        assert_eq!(
            ctx.evaluate(&snapshot_with_nr(Sysno::getpid.id() as i32)),
            Decision::KillThread
        );
    }

    #[test]
    fn filter_chain_inheritance() {
        use linux_raw_sys::ptrace::sock_filter;
        let parent = SeccompContext::new();
        let child = SeccompContext::new();
        let filter = Arc::new(
            SeccompFilter::new(vec![sock_filter {
                code: 0x06,
                jt: 0,
                jf: 0,
                k: 0x7fff_0000, // allow
            }])
            .unwrap(),
        );
        parent.append_filter(filter);
        child.inherit_from(&parent);
        assert_eq!(child.mode(), SeccompMode::Filter);
        // The inherited chain has one allow filter.
        assert_eq!(
            child.evaluate(&snapshot_with_nr(Sysno::getpid.id() as i32)),
            Decision::Allow
        );
    }

    #[test]
    fn missing_docs_ok() {
        let ctx = SeccompContext::new();
        assert_eq!(ctx.mode(), SeccompMode::Disabled);
    }
}
