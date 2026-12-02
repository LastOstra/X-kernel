// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Task ownership for a guest sleep transaction on the boot CPU.

use alloc::sync::Arc;
use core::marker::PhantomData;

use kcpu_id_map::{KCpuMask, KCpuMaskExt, LogicalCpuId};
use kerrno::{KError, KResult};
use khal::time::MonotonicSuspendToken;
use kspin::{NoPreemptIrqSave, SpinNoIrq};
use ktime_types::TimeSpan;

use super::{ParkMode, ParkedCpus};
use crate::{TaskInner, freezer::SystemFrozenTasks, timer_suspend::LocalTimerSuspend};

const BOOT_CPU: LogicalCpuId = LogicalCpuId::new(0);
pub(super) const CPU_PARK_TIMEOUT: TimeSpan = TimeSpan::from_secs(5);

/// Only the scheduler-created, boot-affined PM task receives this capability.
/// It is borrowed by the statically linked coordinator and cannot migrate
/// between tasks or escape the transaction.
pub struct SleepTask {
    _local: PhantomData<*mut ()>,
}

/// Admission to the scheduler-owned PM task. The provider implements the
/// system policy; it never hands its task credential to device callbacks.
#[kiface::interface]
pub trait GuestSleepTaskIf {
    /// Runs the system transaction synchronously on the boot CPU.
    fn run(owner: &mut SleepTask) -> KResult;
}

/// Starts a dedicated boot-affined kernel task and waits at freezer-aware
/// safe points. The requesting task retains its original CPU and cgroup masks.
///
/// # Errors
/// Returns a context or freezer error, or the coordinator's terminal result.
pub fn request_guest_sleep() -> KResult {
    if !crate::is_sleepable_context() {
        return Err(KError::BadState);
    }
    let mut wait = crate::future::PreparedTaskWait::prepare()?;
    let waker = wait.waker();
    let reply = Arc::new(SpinNoIrq::new(None));
    let worker_reply = reply.clone();
    let task = TaskInner::new_pidless_kthread(
        move || {
            let result = GuestSleepTaskIf::run(&mut SleepTask {
                _local: PhantomData,
            });
            *worker_reply.lock() = Some(result);
            waker.wake();
        },
        "guest-pm".into(),
        kbuild_config::TASK_STACK_SIZE,
    );
    task.set_cpumask(KCpuMask::one_shot_logical(BOOT_CPU));
    let _worker = crate::spawn_task(task);
    loop {
        if let Some(result) = reply.lock().take() {
            return result;
        }
        wait.park_at_pm_checkpoint().map_err(|_| KError::BadState)?;
    }
}

/// Issued only for the synchronous call that installs firmware wake storage.
pub struct PreparingWake<'a> {
    _owner: &'a mut SleepTask,
    _frozen: &'a SystemFrozenTasks,
}

/// Issued only by the owner after its remote callbacks have been joined.
pub struct FinishingWake<'a> {
    _owner: &'a mut SleepTask,
}

/// Platform-specific firmware sleep configuration.
#[cfg(target_arch = "x86_64")]
pub type SleepConfig = [u8; 2];
/// Device-tree platforms discover a single firmware suspend-to-RAM state.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub type SleepConfig = ();

/// Platform operations paired by the scheduler's wake-storage guard.
#[kiface::interface]
pub trait GuestWakeIf {
    /// Claims platform wake storage on the boot CPU.
    fn prepare(phase: &mut PreparingWake<'_>, sleep_types: SleepConfig) -> KResult;
    /// Releases wake storage after all parked callbacks have completed.
    fn finish(phase: &mut FinishingWake<'_>);
}

/// Retains boot affinity and task admission until all callbacks have returned.
pub struct PreparedWake<'a> {
    cpus: Option<ParkedCpus>,
    owner: &'a mut SleepTask,
    _frozen: &'a SystemFrozenTasks,
}

impl SleepTask {
    /// Claims wake storage while the preparing task owns the freezer gate.
    ///
    /// # Errors
    /// Returns the firmware or platform admission error before parking any CPU.
    pub fn prepare<'a>(
        &'a mut self,
        frozen: &'a SystemFrozenTasks,
        sleep_types: SleepConfig,
    ) -> KResult<PreparedWake<'a>> {
        GuestWakeIf::prepare(
            &mut PreparingWake {
                _owner: self,
                _frozen: frozen,
            },
            sleep_types,
        )?;
        Ok(PreparedWake {
            cpus: None,
            owner: self,
            _frozen: frozen,
        })
    }
}

impl PreparedWake<'_> {
    /// Runs the coordinator's hardware transition with all remote CPUs
    /// acknowledged. On return only the boot CPU may schedule; the guard
    /// continues to hold the remote callbacks through device recovery.
    ///
    /// # Errors
    /// Returns a rendezvous error after joining any partially queued work.
    pub fn transition<T, U>(
        &mut self,
        body: impl FnOnce(
            &ParkedCpus,
            &LocalTimerSuspend,
            &MonotonicSuspendToken,
            &NoPreemptIrqSave,
        ) -> T,
        settle: impl FnOnce(T) -> U,
    ) -> KResult<U> {
        if self.cpus.is_some() {
            return Err(KError::BadState);
        }
        let parked = ParkedCpus::acquire_inner(CPU_PARK_TIMEOUT, ParkMode::Platform)
            .map_err(|_| KError::ResourceBusy)?;
        let cpus = self.cpus.insert(parked);
        let result = with_local_hardware_quiesced(cpus, body).map(|(mut events, value)| {
            let result = settle(value);
            let _critical = NoPreemptIrqSave::new();
            assert!(events.resume().is_ok());
            result
        });
        // Both the pre-entry rollback and resumed path have finished touching
        // local hardware before releasing the boot CPU's scheduling pin.
        drop(cpus.pin.take());
        result
    }
}

fn with_local_hardware_quiesced<T>(
    cpus: &ParkedCpus,
    body: impl FnOnce(&ParkedCpus, &LocalTimerSuspend, &MonotonicSuspendToken, &NoPreemptIrqSave) -> T,
) -> KResult<(LocalTimerSuspend, T)> {
    let critical = NoPreemptIrqSave::new();
    khal::quiesce_nmi();
    let mut events = crate::timer_suspend::suspend_local_timer().map_err(|_| KError::BadState)?;
    let clock = match khal::time::suspend_monotonic_clock() {
        Ok(clock) => clock,
        Err(_) => {
            assert!(events.restore_hardware().is_ok());
            assert!(events.resume().is_ok());
            return Err(KError::BadState);
        }
    };
    let result = body(cpus, &events, &clock, &critical);
    assert!(khal::time::resume_monotonic_clock(&clock).is_ok());
    assert!(events.restore_hardware().is_ok());
    Ok((events, result))
}

impl Drop for PreparedWake<'_> {
    fn drop(&mut self) {
        drop(self.cpus.take());
        GuestWakeIf::finish(&mut FinishingWake { _owner: self.owner });
    }
}
