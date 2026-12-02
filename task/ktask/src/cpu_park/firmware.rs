// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Firmware stop/start handshake for pinned remote Stop callbacks.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

use kcpu_id_map::{RawCpuId, raw_cpu_id};
use kerrno::{KError, KResult};

use super::{ParkMode, ParkedCpus};

const WAITING: u8 = 0;
const REQUESTED: u8 = 1;
const IN_FIRMWARE: u8 = 2;
const RETURNED: u8 = 3;
const FAILED: u8 = 4;

/// Only the pinned Stop callback receives this publication slot.
pub struct StoppingCpu<'a>(&'a AtomicUsize);

impl StoppingCpu<'_> {
    /// Publishes the platform-private, retained frame before the firmware stop.
    pub fn publish_frame(&mut self, physical: usize) {
        self.0.store(physical, Ordering::Release);
    }
}

/// Issued after firmware confirms the target CPU stopped.
pub struct StoppedCpu {
    raw: RawCpuId,
    frame: usize,
}

impl StoppedCpu {
    /// Returns the firmware CPU identifier and its retained platform frame.
    pub fn context(&self) -> (RawCpuId, usize) {
        (self.raw, self.frame)
    }
}

/// Operations supplied by the unique architecture firmware backend.
#[kiface::interface]
pub trait FirmwareCpuIf {
    /// Stops the calling CPU and returns when it has restarted or firmware refuses.
    fn stop(phase: &mut StoppingCpu<'_>) -> KResult;
    /// Reads firmware's authoritative target power state.
    fn stopped(cpu: RawCpuId) -> KResult<bool>;
    /// Restarts exactly one stopped CPU from its saved platform context.
    fn restart(phase: StoppedCpu) -> KResult;
}

pub(super) struct CpuTransition {
    state: AtomicU8,
    frame: AtomicUsize,
}

// The logical monotonic clock is frozen here. A deadline for firmware
// handshakes must sample the hardware counter, starting anew after wake.
fn deadline_expired(start: kiface_time_api::TimerTicks) -> bool {
    let elapsed = kiface_time_api::CounterSourceIf::now_ticks().wrapping_duration_since(start);
    khal::time::ticks_to_span(elapsed) >= super::system_sleep::CPU_PARK_TIMEOUT
}

impl CpuTransition {
    pub(super) fn new() -> Self {
        Self {
            state: AtomicU8::new(WAITING),
            frame: AtomicUsize::new(0),
        }
    }

    pub(super) fn await_command(&self, release: &AtomicBool) {
        while !release.load(Ordering::Acquire) {
            if self.state.load(Ordering::Acquire) == REQUESTED
                && self
                    .state
                    .compare_exchange(REQUESTED, IN_FIRMWARE, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                let result = FirmwareCpuIf::stop(&mut StoppingCpu(&self.frame));
                self.state.store(
                    if result.is_ok() { RETURNED } else { FAILED },
                    Ordering::Release,
                );
                return;
            }
            core::hint::spin_loop();
        }
    }

    fn is_stopped(&self, cpu: RawCpuId) -> KResult<bool> {
        if self.state.load(Ordering::Acquire) == FAILED {
            return Err(KError::Io);
        }
        Ok(self.frame.load(Ordering::Acquire) != 0 && FirmwareCpuIf::stopped(cpu)?)
    }

    fn recover(&self, cpu: RawCpuId) {
        // Cancel even a late callback before it can enter firmware. Once it
        // commits to entry, keep the callback storage pinned through restart.
        if self
            .state
            .compare_exchange(REQUESTED, WAITING, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return;
        }
        let start = kiface_time_api::CounterSourceIf::now_ticks();
        while self.state.load(Ordering::Acquire) == IN_FIRMWARE {
            // This CPU may still resume into its retained stack. Losing the
            // firmware status service is fatal once rollback can no longer
            // establish ownership; dropping the stack would be unsound.
            assert!(!deadline_expired(start), "firmware CPU recovery timed out");
            if self.is_stopped(cpu).unwrap_or(false) {
                let frame = self.frame.load(Ordering::Acquire);
                assert!(FirmwareCpuIf::restart(StoppedCpu { raw: cpu, frame }).is_ok());
                let start = kiface_time_api::CounterSourceIf::now_ticks();
                while self.state.load(Ordering::Acquire) == IN_FIRMWARE {
                    assert!(!deadline_expired(start), "restarted CPU did not return");
                    core::hint::spin_loop();
                }
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// Only an acknowledged platform rendezvous may issue this credential.
pub struct FirmwareEntry<'a> {
    _parked: &'a ParkedCpus,
}

/// Firmware operation entered with stopped secondary CPUs and masked local IRQs.
#[kiface::interface]
pub trait FirmwareEntryIf {
    /// Enters the platform's system suspend state and returns on wake or refusal.
    fn enter(phase: &mut FirmwareEntry<'_>) -> KResult;
}

impl ParkedCpus {
    /// Enters firmware only after all target harts/PEs have stopped. A failed
    /// preparation restarts every participant that accepted a stop request.
    pub fn enter_firmware(
        &self,
        _events: &crate::timer_suspend::LocalTimerSuspend,
        _clock: &khal::time::MonotonicSuspendToken,
        _critical: &kspin::NoPreemptIrqSave,
    ) -> KResult {
        if self.mode != ParkMode::Platform {
            return Err(KError::BadState);
        }
        let mut requested = 0;
        let result = (|| {
            for p in &self.participants {
                let cpu = raw_cpu_id(p.cpu).ok_or(KError::BadState)?;
                if FirmwareCpuIf::stopped(cpu)? {
                    return Err(KError::BadState);
                }
                let transition = &p.state.firmware;
                transition
                    .state
                    .compare_exchange(WAITING, REQUESTED, Ordering::AcqRel, Ordering::Acquire)
                    .map_err(|_| KError::BadState)?;
                requested += 1;
                let start = kiface_time_api::CounterSourceIf::now_ticks();
                while !transition.is_stopped(cpu)? {
                    if deadline_expired(start) {
                        return Err(KError::TimedOut);
                    }
                    core::hint::spin_loop();
                }
            }
            FirmwareEntryIf::enter(&mut FirmwareEntry { _parked: self })
        })();
        for p in &self.participants[..requested] {
            p.state
                .firmware
                .recover(raw_cpu_id(p.cpu).expect("pinned CPU mapping"));
        }
        result
    }
}
