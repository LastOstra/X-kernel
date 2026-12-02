// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Per-thread seccomp mode and classic-BPF filter chain.

use alloc::{sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicU8, Ordering};

use kerrno::{KError, KResult};
use kseccomp::{Action, Decision, SeccompData, SeccompFilter};
use kspin::SpinNoIrq;
use linux_sysno::Sysno;

/// Maximum number of instructions across one thread's whole filter chain
/// (Linux `MAX_INSNS_PER_PATH`), counting a 4-instruction penalty per filter.
const MAX_INSNS_PER_PATH: usize = (1 << 18) / core::mem::size_of::<kseccomp::SockFilter>();

/// Whether the thread runs `SECCOMP_MODE_DISABLED`, `STRICT`, or `FILTER`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SeccompMode {
    /// No seccomp filter is installed (`SECCOMP_MODE_DISABLED`).
    Disabled,
    /// Only the strict-mode allowlist applies (`SECCOMP_MODE_STRICT`).
    Strict,
    /// The installed filter chain applies (`SECCOMP_MODE_FILTER`).
    Filter,
}

impl SeccompMode {
    /// Returns the Linux `SECCOMP_MODE_*` number for this mode.
    fn linux_mode(self) -> u32 {
        match self {
            Self::Disabled => 0,
            Self::Strict => 1,
            Self::Filter => 2,
        }
    }
}

/// Syscalls Linux `SECCOMP_MODE_STRICT` permits; every other syscall terminates
/// the thread. Linux keeps the same fixed list in `kernel/seccomp.c`
/// (`mode1_syscalls`) and tests it directly instead of installing a program, so
/// strict mode never occupies a slot in the per-thread chain.
static STRICT_ALLOWED_SYSCALLS: &[Sysno] = &[
    Sysno::read,
    Sysno::write,
    Sysno::exit,
    Sysno::rt_sigreturn,
    // Linux appends `__NR_uretprobe` to `mode1_syscalls` on architectures that
    // define it. The call still reaches dispatch, so an unimplemented number
    // reports `ENOSYS` instead of terminating a strict-mode thread.
    #[cfg(target_arch = "x86_64")]
    Sysno::uretprobe,
];

/// The mode and chain move as one value so a reader can never observe a mode
/// that disagrees with the chain it describes.
///
/// `filters` holds the user-installed chain only: strict mode applies
/// [`STRICT_ALLOWED_SYSCALLS`] from the evaluation path, so a strict thread's
/// chain stays empty and its length is exactly what Linux reports.
#[derive(Debug)]
struct SeccompState {
    mode: SeccompMode,
    filters: Vec<Arc<SeccompFilter>>,
}

/// The thread-local seccomp evaluation state.
///
/// The mode and the ordered filter chain are mutated only through the
/// `seccomp(2)` syscall on the owning thread (or a `TSYNC` broadcast),
/// while syscall entry evaluates against the chain. The `SpinNoIrq` guard
/// keeps both mutation and read paths cheap on the syscall hot path; the
/// evaluation path never allocates, so it stays safe under that lock.
///
/// [`SeccompContext::mode_cache`] mirrors [`SeccompState::mode`] so syscall
/// entry can skip the lock entirely while the thread is disabled, which is the
/// overwhelmingly common case. It is written under the same lock as the state
/// it mirrors, so a reader that observes a non-disabled mode also takes the
/// lock and reads a consistent chain.
#[derive(Debug)]
pub struct SeccompContext {
    state: SpinNoIrq<SeccompState>,
    mode_cache: AtomicU8,
}

impl SeccompContext {
    /// Returns a fresh disabled context.
    pub fn new() -> Self {
        Self {
            state: SpinNoIrq::new(SeccompState {
                mode: SeccompMode::Disabled,
                filters: Vec::new(),
            }),
            mode_cache: AtomicU8::new(SeccompMode::Disabled as u8),
        }
    }

    /// Returns whether the thread has no seccomp policy active.
    ///
    /// Lock-free: lets syscall entry skip building the `seccomp_data` snapshot
    /// and taking the chain lock for an unconfined process.
    pub fn is_disabled(&self) -> bool {
        self.mode_cache.load(Ordering::Acquire) == SeccompMode::Disabled as u8
    }

    /// Publishes `mode` as the lock-free fast-path projection.
    ///
    /// Must be called with `self.state` locked, after the state it mirrors has
    /// been updated.
    fn publish_mode(&self, mode: SeccompMode) {
        self.mode_cache.store(mode as u8, Ordering::Release);
    }

    /// Returns the current mode.
    pub(crate) fn mode(&self) -> SeccompMode {
        self.state.lock().mode
    }

    /// Returns the Linux `SECCOMP_MODE_*` number reported by
    /// `prctl(PR_GET_SECCOMP)`.
    pub fn linux_mode(&self) -> u32 {
        self.mode().linux_mode()
    }

    /// Returns the `SECCOMP_MODE_*` number and the user filter-chain length
    /// from one critical section.
    ///
    /// `/proc/<pid>/status` prints both values, and they belong to the same
    /// `SeccompState`; sampling them separately could pair `Seccomp: 0` with a
    /// chain length read after a concurrent install.
    pub fn mode_and_filter_count(&self) -> (u32, usize) {
        let state = self.state.lock();
        (state.mode.linux_mode(), state.filters.len())
    }

    /// Returns whether the fixed strict allowlist is the active policy.
    ///
    /// Linux terminates a strict-mode victim with `SIGKILL` (not the `SIGSYS`
    /// a filter kill delivers), so the caller needs to distinguish the two.
    pub fn is_strict_allowlist(&self) -> bool {
        self.mode() == SeccompMode::Strict
    }

    /// Installs strict mode.
    ///
    /// Strict mode is the kernel's fixed allowlist (`read`, `write`, `_exit`,
    /// `rt_sigreturn`), selected by mode in [`Self::evaluate`] rather than
    /// installed as a chain entry, so no filter is allocated per thread and
    /// the user chain stays empty.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` when the thread is already in filter mode: Linux
    /// `seccomp_may_assign_mode` refuses to change an installed mode, and the
    /// strict allowlist is less restrictive than an arbitrary filter chain.
    pub fn set_strict(&self) -> KResult<()> {
        let mut state = self.state.lock();
        match state.mode {
            // Re-selecting the same mode is idempotent in Linux.
            SeccompMode::Strict => Ok(()),
            SeccompMode::Filter => Err(KError::InvalidInput),
            SeccompMode::Disabled => {
                state.mode = SeccompMode::Strict;
                self.publish_mode(SeccompMode::Strict);
                Ok(())
            }
        }
    }

    /// Appends one filter to the chain and switches to filter mode.
    ///
    /// # Errors
    ///
    /// Returns `InvalidInput` in strict mode (Linux refuses to extend an
    /// installed strict mode with a filter) and `NoMemory` when the chain
    /// would exceed Linux `MAX_INSNS_PER_PATH`.
    pub fn append_filter(&self, filter: Arc<SeccompFilter>) -> KResult<()> {
        let mut state = self.state.lock();
        if state.mode == SeccompMode::Strict {
            return Err(KError::InvalidInput);
        }
        // Linux `MAX_INSNS_PER_PATH`: the whole chain (with a 4-instruction
        // penalty per linked filter) is bounded so evaluation cost stays finite.
        let total: usize = state
            .filters
            .iter()
            .map(|installed| installed.instructions().len() + 4)
            .sum::<usize>()
            + filter.instructions().len()
            + 4;
        if total > MAX_INSNS_PER_PATH {
            return Err(KError::NoMemory);
        }
        state.filters.push(filter);
        state.mode = SeccompMode::Filter;
        self.publish_mode(SeccompMode::Filter);
        Ok(())
    }

    /// Copies the mode and a shallow-cloned filter chain from another
    /// context. Used by `fork`/`clone` (children inherit seccomp state).
    pub fn inherit_from(&self, parent: &Self) {
        // Snapshot before taking this context's lock so no path holds two
        // contexts' locks at once.
        let (mode, filters) = {
            let parent_state = parent.state.lock();
            (parent_state.mode, parent_state.filters.clone())
        };
        let mut state = self.state.lock();
        state.mode = mode;
        state.filters = filters;
        self.publish_mode(mode);
    }

    /// Reports whether this context can be brought to `caller`'s chain by a
    /// `TSYNC` without becoming more permissive.
    ///
    /// Mirrors Linux `seccomp_can_sync_threads`: a thread must be disabled, or
    /// its chain must be a prefix of the caller's, so synchronisation only ever
    /// adds restrictions.
    pub fn is_syncable_with(&self, caller: &Self) -> bool {
        let caller_chain = caller.state.lock().filters.clone();
        can_adopt(&self.state.lock(), &caller_chain)
    }

    /// Adopts `caller`'s chain for a `TSYNC` broadcast.
    ///
    /// Re-validates under this context's own lock (a sibling may have installed
    /// a filter since the caller's pre-check), so a restriction can never be
    /// removed: an unsynchronisable sibling keeps its own stricter chain and
    /// this returns `false`. Mode and chain are updated together.
    ///
    /// A strict caller never reaches this path: `append_filter` refuses strict
    /// mode, so the caller has a user chain before the group is walked.
    pub fn sync_from(&self, caller: &Self) -> bool {
        let caller_chain = caller.state.lock().filters.clone();
        let mut state = self.state.lock();
        if !can_adopt(&state, &caller_chain) {
            return false;
        }
        state.filters = caller_chain;
        if state.mode == SeccompMode::Disabled {
            state.mode = SeccompMode::Filter;
            self.publish_mode(SeccompMode::Filter);
        }
        true
    }

    /// Evaluates the active policy against a `seccomp_data` snapshot.
    ///
    /// Strict mode checks [`STRICT_ALLOWED_SYSCALLS`]; filter mode runs the
    /// user chain and the highest-precedence result wins. A disabled context
    /// returns `Allow` from the lock-free mode cache without taking the chain
    /// lock, so an unconfined process pays one atomic load per syscall.
    pub fn evaluate(&self, data: &SeccompData) -> Decision {
        if self.mode_cache.load(Ordering::Acquire) == SeccompMode::Disabled as u8 {
            return Decision::Allow;
        }
        let state = self.state.lock();
        match state.mode {
            // The cache is the fast path; re-check the sampled state so a
            // non-strict mode is never evaluated against a stale assumption.
            SeccompMode::Disabled => Decision::Allow,
            SeccompMode::Strict => strict_decision(data),
            SeccompMode::Filter => kseccomp::highest_priority(state.filters.iter().map(|filter| {
                Action::from_ret(kseccomp::run(filter.instructions(), data.as_bytes()))
            })),
        }
    }
}

/// Returns the strict-mode decision for `data`: the allowlisted syscalls are
/// permitted and everything else terminates the thread.
///
/// The syscall layer maps this denial to `SIGKILL` (Linux
/// `__secure_computing_strict`), while a filter returning
/// `SECCOMP_RET_KILL_*` delivers `SIGSYS`.
fn strict_decision(data: &SeccompData) -> Decision {
    let nr = data.sysno() as u32;
    if STRICT_ALLOWED_SYSCALLS
        .iter()
        .any(|sysno| sysno.id() as u32 == nr)
    {
        Decision::Allow
    } else {
        Decision::KillThread
    }
}

/// Returns whether `state` may adopt `caller_chain` without losing a
/// restriction, mirroring Linux `seccomp_can_sync_threads`.
fn can_adopt(state: &SeccompState, caller_chain: &[Arc<SeccompFilter>]) -> bool {
    match state.mode {
        SeccompMode::Disabled => true,
        SeccompMode::Filter => is_prefix(&state.filters, caller_chain),
        // Linux refuses to synchronise a thread that is in strict mode.
        SeccompMode::Strict => false,
    }
}

/// Returns whether `mine` is a prefix of `theirs` by filter identity, so
/// adopting `theirs` only appends filters.
fn is_prefix(mine: &[Arc<SeccompFilter>], theirs: &[Arc<SeccompFilter>]) -> bool {
    mine.len() <= theirs.len()
        && mine
            .iter()
            .zip(theirs.iter())
            .all(|(mine, theirs)| Arc::ptr_eq(mine, theirs))
}

impl Default for SeccompContext {
    fn default() -> Self {
        Self::new()
    }
}

unittest::path_mod_test!(tests, "../../ut-tests/seccomp.rs");
