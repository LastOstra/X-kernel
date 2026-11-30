// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::sync::Arc;
use core::ops::Deref;

use fs_context::{FsStruct, init_fs};
use kcred::Cred;
use ksync::Mutex;
use ktask::current;
use ktime_types::{CpuClockKind, TimeSpan};

use super::{AsThread, CurrentThread, Thread};
use crate::{LiveAddressSpace, Pid, Process, Tid};

impl Deref for CurrentThread {
    type Target = Thread;

    fn deref(&self) -> &Self::Target {
        self.0.as_thread()
    }
}

impl CurrentThread {
    /// Returns the current task's subjective credentials.
    pub fn cred(&self) -> Arc<Cred> {
        self.subjective_cred()
    }

    /// Returns an uncommitted copy of the current subjective credentials.
    pub fn prepare_creds(&self) -> Cred {
        self.cred().prepare()
    }

    /// Commits a prepared credential to the current task.
    ///
    /// # Panics
    ///
    /// Panics if objective and subjective pointers differ because credentials
    /// are overridden when commit is attempted.
    pub fn commit_creds(&self, cred: Cred) {
        self.commit_cred(cred);
    }

    /// Commits exec credentials and publishes the final image dumpable state
    /// before the new identity becomes visible.
    ///
    /// `secure_exec` selects Linux `setup_new_exec()`'s non-dumpable result for
    /// set-ID/file-capability execs; every other exec restores
    /// `SUID_DUMP_USER`. Publishing dumpable first keeps a concurrent
    /// ptrace-style observer from pairing the new identity with a stale value.
    pub fn commit_exec_creds(&self, cred: Cred, secure_exec: bool) {
        let dumpable = if secure_exec {
            crate::DUMPABLE_DISABLED
        } else {
            crate::DUMPABLE_USER
        };
        self.commit_cred_with_dumpable(cred, Some(dumpable));
    }
}

/// Returns a handle to the current task for user-thread access.
///
/// The handle itself is not validated here. Dereferencing it requires an
/// installed Thread runtime and panics for a kernel task.
pub fn current_user_thread() -> CurrentThread {
    CurrentThread(current().clone())
}

/// Returns the current user-visible thread identifier.
pub fn current_user_tid() -> Tid {
    with_current_user_thread(Thread::tid)
}

/// Returns the current process's visible PID without cloning a task handle.
pub fn current_user_pid() -> Pid {
    with_current_user_thread(|thread| thread.process().visible_pid())
}

/// Returns the current process's visible parent PID, or `0` when it has none.
pub fn current_user_ppid() -> Pid {
    with_current_user_thread(|thread| thread.process().visible_parent_pid().unwrap_or(0))
}

/// Returns the current filesystem context for shared current-path helpers.
///
/// # Panics
///
/// Panics if a current user thread has already detached its filesystem
/// context. A kernel task instead uses the initialized global filesystem context.
pub fn current_fs_context() -> Arc<Mutex<FsStruct>> {
    current()
        .try_as_thread()
        .map(|thread| {
            thread
                .process()
                .fs_context()
                .expect("current user thread must still expose process fs context")
        })
        .unwrap_or_else(init_fs)
}

/// Returns the current process-owned filesystem context.
///
/// # Panics
///
/// Panics if the current task is not a user thread or if the process runtime
/// has already detached its filesystem context, such as during late process exit.
pub fn current_user_process_fs_context() -> Arc<Mutex<FsStruct>> {
    current_user_process()
        .fs_context()
        .expect("current user thread must still expose process fs context")
}

/// Returns the current process-owned address space.
///
/// # Panics
///
/// Panics if the current task is not a user thread or if the process runtime
/// has already detached its address space, such as during late process exit.
pub fn current_user_process_address_space() -> LiveAddressSpace {
    current_user_process()
        .address_space()
        .expect("current user thread must still expose process address space")
}

/// Returns the current process's bound MM identity without taking the MM mutex.
///
/// The process binding lock selects the identity. Each MM has an immutable
/// identity, but successful exec replaces the binding and its returned identity.
///
/// # Panics
///
/// Panics if the current task is not a user thread or if the process runtime
/// has already detached.
pub fn current_user_mm_id() -> u64 {
    current_user_process()
        .mm_id()
        .expect("current user thread must still expose process address space")
}

/// Returns the current stable process identity.
pub fn current_user_process() -> Arc<Process> {
    with_current_user_thread(|thread| thread.process().clone())
}

/// Returns the current process when the task is a user thread, `None` for
/// kernel tasks whose mount context has no PID namespace to observe.
pub fn try_current_user_process() -> Option<Arc<Process>> {
    current()
        .try_as_thread()
        .map(|thread| thread.process().clone())
}

/// Executes a closure with the current user thread.
///
/// Borrows the current task instead of cloning a task handle, so hot syscall
/// paths that only read thread/process state pay no reference-count traffic.
pub fn with_current_user_thread<R>(f: impl FnOnce(&Thread) -> R) -> R {
    let task = current();
    let thread = task.try_as_thread().expect("kernel task");
    f(thread)
}

/// Samples the calling thread's CPU clock of the given Linux kind.
///
/// Mirrors Linux `cpu_clock_sample`, dispatching by kind so each reads only
/// what it needs:
///
/// * SCHED is the scheduler view (`task_sched_runtime()`): reading charges the
///   running interval before the value returns.
/// * PROF and VIRT read the raw tick-classified split (`task_cputime()`): the
///   interval still running is not charged, so they advance per tick only.
///
/// Neither consumes the user/system split adjusted for interval timers and
/// rusage. [`CpuClockKind::span`] remains the full-sample mapping for consumers
/// that already hold a complete sample (group sampling, the tick), not a
/// wrapper around this single-value read.
///
/// Execution context: PROF and VIRT require a current process thread, reading
/// the calling thread's raw counters; SCHED requires only the current task's
/// shared execution path (a user thread is not needed; no process or
/// thread-group state is read). Never sleeps. SCHED takes the local run-queue
/// lock with IRQs and preemption masked, so it is valid from task and interrupt
/// context once the scheduler is up, but the caller must not already hold that
/// lock or a guard that implies it; PROF and VIRT are lock-free reads valid
/// from any context that may read the current thread.
///
/// # Panics
///
/// PROF and VIRT panic if the current task is not a user thread. SCHED panics
/// if the current task or its run queue has not been initialized.
pub fn current_thread_cpu_clock(kind: CpuClockKind) -> TimeSpan {
    match kind {
        CpuClockKind::Sched => TimeSpan::from_nanos(ktask::refresh_current_execution_runtime_ns()),
        CpuClockKind::Prof => {
            let (utime, stime) = current_user_thread().raw_cpu_time();
            TimeSpan::from_nanos(utime.saturating_add(stime))
        }
        CpuClockKind::Virt => TimeSpan::from_nanos(current_user_thread().raw_cpu_time().0),
    }
}

/// Current-task descriptor access, applying the process's live descriptor limit.
/// This view owns only a task reference, not a second files binding.
pub struct CurrentFiles(CurrentThread);

impl Deref for CurrentFiles {
    type Target = kresources::TaskFiles;

    fn deref(&self) -> &Self::Target {
        self.0.files()
    }
}

impl CurrentFiles {
    /// Returns the current process's descriptor soft limit.
    pub fn max_nofile(&self) -> u64 {
        self.0.process_runtime().resources().max_nofile()
    }

    /// Installs an open file using the current process's descriptor soft limit.
    ///
    /// # Errors
    /// Forwards table detachment and descriptor allocation errors.
    pub fn add_file(&self, file: Arc<kvfs::VfsFile>, cloexec: bool) -> kerrno::KResult<i32> {
        self.0.files().add_file(self.max_nofile(), file, cloexec)
    }

    /// Duplicates a descriptor at/above `minimum` using the live process limit.
    ///
    /// # Errors
    /// Forwards source lookup, minimum, detachment and allocation errors.
    pub fn duplicate_file_from(
        &self,
        fd: i32,
        minimum: i32,
        cloexec: bool,
    ) -> kerrno::KResult<i32> {
        self.0
            .files()
            .duplicate_file_from(self.max_nofile(), fd, minimum, cloexec)
    }

    /// Duplicates a descriptor using the current process's descriptor soft limit.
    ///
    /// # Errors
    /// Forwards source lookup, table detachment and allocation errors.
    pub fn duplicate_file(&self, fd: i32, cloexec: bool) -> kerrno::KResult<i32> {
        self.0
            .files()
            .duplicate_file(self.max_nofile(), fd, cloexec)
    }
}

/// Returns descriptor access for the current user task.
///
/// # Panics
/// Dereferencing the view outside a user task panics.
pub fn current_files() -> CurrentFiles {
    CurrentFiles(current_user_thread())
}
