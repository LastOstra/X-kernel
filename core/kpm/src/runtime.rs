// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Reset-aware guest system sleep coordinator.

use kdriver::power::SuspendedDevices;
#[cfg(target_arch = "x86_64")]
use khal::power::SystemSleepIf;
use ktask::{
    KtaskRef,
    cpu_park::system_sleep::{GuestSleepTaskIf, PreparedWake, SleepTask},
    freezer::{FreezeCancellation, infrastructure_tasks},
};
use ktime::{RtcSleepAccounting, RtcSleepError};
use ktime_types::TimeSpan;

use super::*;

#[cfg(target_arch = "x86_64")]
struct Persistent;
#[cfg(target_arch = "x86_64")]
impl PersistentClock for Persistent {
    fn read(&mut self) -> Option<ktime_types::SystemTime> {
        SystemSleepIf::persistent_time()
    }

    fn resolution(&self) -> TimeSpan {
        TimeSpan::from_secs(1)
    }
}

fn driver_error(error: driver_base::DriverError) -> KError {
    log::warn!("guest suspend device error: {error:?}");
    match error {
        driver_base::DriverError::Unsupported => KError::OperationNotSupported,
        driver_base::DriverError::ResourceBusy => KError::ResourceBusy,
        _ => KError::Io,
    }
}
fn freeze_error(error: SuspendError) -> KError {
    log::warn!("guest suspend preparation error: {error:?}");
    KError::ResourceBusy
}

#[kiface::provide]
impl GuestSleepTaskIf {
    fn run(owner: &mut SleepTask) -> KResult {
        suspend_on_boot_cpu(owner)
    }
}

fn suspend_on_boot_cpu(owner: &mut SleepTask) -> KResult {
    let mut devices = kdriver::power::PowerDevices::prepare().map_err(driver_error)?;
    #[cfg(target_arch = "x86_64")]
    let persistent = Persistent;
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let persistent =
        rtc_driver::RtcClock::from_device_tree().ok_or(KError::OperationNotSupported)?;
    let mut accounting = RtcSleepAccounting::new(
        persistent,
        TimeSpan::from_secs(86400),
        TimeSpan::from_millis(100),
    )
    .map_err(|_| KError::BadState)?;
    let mut exemptions: alloc::vec::Vec<KtaskRef> =
        infrastructure_tasks().map_err(|_| KError::ResourceBusy)?;
    exemptions.push(RcuPmTaskIf::grace_period_worker().ok_or(KError::BadState)?);
    #[cfg(target_arch = "x86_64")]
    let sleep_types = kdriver::power::s3_sleep_types().ok_or(KError::OperationNotSupported)?;
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    let sleep_types = ();
    let task_cancel = FreezeCancellation::new();
    let queue_cancel = kworkng::QueueFreezeCancellation::new();
    let preparation = freeze_system_workqueues(
        SuspendTasks {
            exempt: &exemptions,
            timeout: TimeSpan::from_secs(5),
            cancellation: &task_cancel,
        },
        SuspendWorkqueues {
            queues: &[],
            timeout: TimeSpan::from_secs(5),
            cancellation: &queue_cancel,
        },
    )
    .map_err(freeze_error)?;
    let mut platform = owner.prepare(preparation.frozen_tasks(), sleep_types)?;
    // Ordinary task/worker producers are frozen; recovery is synchronous
    // and does not depend on pending work in the kernel normal service.
    let queues = kworkng::freeze_system_normal_queue(TimeSpan::from_secs(5), &queue_cancel)
        .map_err(|_| KError::ResourceBusy)?;
    log::info!("guest suspend: tasks and normal queue frozen");
    let suspended = match devices.suspend_for_system_sleep() {
        Ok(suspended) => suspended,
        Err(error) => {
            assert!(
                devices.resume().is_ok(),
                "device preparation rollback failed"
            );
            drop(platform);
            drop(queues);
            drop(preparation);
            return Err(driver_error(error));
        }
    };
    log::info!("guest suspend: device callbacks completed");
    let result = sleep_interval(&mut platform, &suspended, &mut accounting);
    assert!(suspended.resume().is_ok(), "guest device recovery failed");
    drop(platform);
    drop(queues);
    drop(preparation);
    log::info!("guest resume: CPUs, devices, queues and tasks restored");
    result
}
fn sleep_interval<C: PersistentClock>(
    platform: &mut PreparedWake<'_>,
    devices: &SuspendedDevices<'_>,
    accounting: &mut RtcSleepAccounting<C>,
) -> KResult<()> {
    let mut session = accounting.begin().map_err(|_| KError::Io)?;
    platform.transition(
        |cpus, events, clock, critical| {
            log::info!(
                "guest suspend: {} remote CPUs acknowledged",
                cpus.remote_cpu_count()
            );
            assert!(session.mark_suspended().is_ok());
            log::info!("guest suspend: entering platform S3");
            let entered = guest_entry::enter_and_restart(cpus, devices, events, clock, critical);
            (session, entered)
        },
        |(mut session, entered)| {
            let settled: Result<TimeSpan, RtcSleepError> = session.resume_from_rtc();
            log::info!("guest resume: platform returned, sleep accounting {settled:?}");
            entered.and_then(|_| settled.map(|_| ()).map_err(|_| KError::Io))
        },
    )?
}
