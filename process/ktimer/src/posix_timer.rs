// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! POSIX timer configuration, clock mapping, and overrun bookkeeping.

use alloc::sync::Weak;

use kerrno::{KError, KResult};
use ksignal::{PreparedTimerRecord, Signo, TimerSignalOrigin, TimerSignalTarget};
use ktime_types::{
    BoottimeInstant, ClockId, CpuClockKind, MonotonicInstant, ProcessCpuInstant, SystemTime,
    TaskCputime, TimeSpan,
};

use crate::{
    Pid, Tid,
    delivery::{TimerDelivery, TimerSignal},
    interval_timer::{ITimer, TimerInstant},
};

/// Validated configuration consumed by timer admission.
pub struct PosixTimerConfig {
    clock: PosixTimerClock,
    clock_target: Option<Tid>,
    notify: PosixTimerCreateNotify,
    origin: Weak<dyn TimerSignalOrigin>,
    target: TimerSignalTarget,
    record: Option<PreparedTimerRecord>,
}

/// Rejected admission retaining the unconsumed timer configuration.
///
/// Move this value out of the timer-manager critical section before releasing
/// it. Rejection must not destroy resources prepared outside that section.
pub struct PosixTimerCreateError {
    error: KError,
    config: PosixTimerConfig,
}

impl PosixTimerCreateError {
    pub(crate) fn new(error: KError, config: PosixTimerConfig) -> Self {
        Self { error, config }
    }

    /// Recovers the error and configuration for unlocked release or retry.
    pub fn into_parts(self) -> (KError, PosixTimerConfig) {
        (self.error, self.config)
    }
}

impl core::fmt::Debug for PosixTimerCreateError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PosixTimerCreateError")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl PosixTimerConfig {
    /// Validates the clock before entering the timer-manager critical section.
    ///
    /// This stage reserves notification storage and publishes no timer identity. The
    /// syscall layer must already have validated the notification target.
    /// Call in a sleepable, reclaim-safe task context without timer or signal
    /// locks, IRQ/preemption exclusion or locks required by reclaim. SIGEV_NONE
    /// performs no notification allocation. Nested timer-map/alarm allocations
    /// are not covered by this reservation.
    ///
    /// `origin` must name the runtime admitting this timer. Weak ownership
    /// avoids a pending-queue/runtime cycle and allocates no reference storage.
    /// `target` must be the already captured signal destination selected by the
    /// notification request. Numeric routing fields are descriptive only for
    /// POSIX dispatch. SIGEV_NONE retains no signal record and never sends.
    ///
    /// `clock_target` is the per-thread clock target resolved at the syscall
    /// boundary from the FD-encoded `CPUCLOCK_PERTHREAD` bit: `Some(tid)` for a
    /// thread CPU clock, `None` for a process/group clock or a wall clock. The
    /// caller (the process runtime) has already validated the target is in this
    /// thread group; the manager only partitions its base caches by it.
    ///
    /// # Errors
    /// Returns InvalidInput for an unsupported clock, or NoMemory if reservation fails.
    pub fn new(
        clock: ClockId,
        clock_target: Option<Tid>,
        notify: PosixTimerCreateNotify,
        origin: Weak<dyn TimerSignalOrigin>,
        target: TimerSignalTarget,
    ) -> KResult<Self> {
        Self::new_with_reservation(
            clock,
            clock_target,
            notify,
            origin,
            target,
            PreparedTimerRecord::new,
        )
    }

    fn new_with_reservation(
        clock: ClockId,
        clock_target: Option<Tid>,
        notify: PosixTimerCreateNotify,
        origin: Weak<dyn TimerSignalOrigin>,
        target: TimerSignalTarget,
        reserve: impl FnOnce(Weak<dyn TimerSignalOrigin>) -> KResult<PreparedTimerRecord>,
    ) -> KResult<Self> {
        let clock = PosixTimerClock::from_clock_id(clock).ok_or(KError::InvalidInput)?;
        let record = match notify {
            PosixTimerCreateNotify::None => None,
            PosixTimerCreateNotify::Signal { .. } => Some(reserve(origin.clone())?),
        };
        Ok(Self {
            clock,
            clock_target,
            notify,
            origin,
            target,
            record,
        })
    }

    pub(crate) fn into_timer(self, timer_id: i32, signal_seq: u64) -> PosixTimer {
        PosixTimer::new(self, timer_id, signal_seq)
    }

    /// Rebuilds a configuration from an already-decoded clock and reservation,
    /// bypassing `clock_id` validation and record allocation. For callers that
    /// hold a `PosixTimerClock` directly (the unit-test harness); production
    /// goes through [`Self::new`], which decodes and reserves in one step.
    #[cfg(unittest)]
    pub(crate) fn from_parts(
        clock: PosixTimerClock,
        clock_target: Option<Tid>,
        notify: PosixTimerCreateNotify,
        origin: Weak<dyn TimerSignalOrigin>,
        target: TimerSignalTarget,
        record: Option<PreparedTimerRecord>,
    ) -> Self {
        Self {
            clock,
            clock_target,
            notify,
            origin,
            target,
            record,
        }
    }
}

/// Notification configuration requested at `timer_create`.
#[derive(Clone, Copy)]
pub enum PosixTimerCreateNotify {
    /// `SIGEV_NONE`: track expirations without notifying anyone.
    None,
    /// `SIGEV_SIGNAL` (or `SIGEV_THREAD_ID` when `target_tid` is set).
    Signal {
        /// Signal number to deliver on expiration.
        signo: Signo,
        /// Thread-directed target for `SIGEV_THREAD_ID`; process-directed
        /// when `None`.
        target_tid: Option<Tid>,
        /// `sigval` payload source.
        value: PosixTimerSigValue,
    },
}

/// Source of the `sigval` payload carried by POSIX timer signals.
#[derive(Clone, Copy)]
pub enum PosixTimerSigValue {
    /// Use the exact `union sigval` bits provided by the user.
    Explicit(TimerSigValue),
    /// Use the kernel timer ID as the payload (POSIX default).
    TimerId,
}

/// Opaque `union sigval` carrier preserving the raw ABI bits.
#[derive(Clone, Copy)]
pub struct TimerSigValue {
    raw_bits: usize,
}

impl TimerSigValue {
    /// Wraps the complete pointer-sized bits of a user-provided `sigval`.
    pub fn from_raw_bits(raw_bits: usize) -> Self {
        Self { raw_bits }
    }

    pub(crate) fn from_timer_id(timer_id: i32) -> Self {
        Self {
            raw_bits: timer_id as usize,
        }
    }

    pub(crate) fn raw_bits(self) -> usize {
        self.raw_bits
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum PosixTimerClock {
    Realtime,
    Monotonic,
    Boottime,
    /// A Linux CPU clock, process- or thread-scoped; the kind selects which
    /// part of one raw `TaskCputime` sample drives this timer. The scope is
    /// carried separately by `PosixTimer::clock_target`, mirroring Linux
    /// `it_clock`'s `CPUCLOCK_*` kind bits versus `it.cpu.pid`'s target. The
    /// caller samples the targeted scope, so this variant is scope-neutral.
    Cpu(CpuClockKind),
}

impl PosixTimerClock {
    /// Restricts an already-decoded semantic clock to the set a POSIX timer
    /// can bind to, mirroring `timerfd_clock`. The syscall boundary decodes
    /// the raw ABI once (including the FD-encoded CPU-clock target and scope),
    /// so this only selects the supported kinds and never re-parses clock IDs.
    /// Process- and thread-scoped CPU clocks share the scope-neutral `Cpu`
    /// kind; the scope rides in `PosixTimer::clock_target`.
    pub(crate) fn from_clock_id(clock: ClockId) -> Option<Self> {
        match clock {
            ClockId::Realtime => Some(Self::Realtime),
            ClockId::Monotonic => Some(Self::Monotonic),
            ClockId::Boottime => Some(Self::Boottime),
            ClockId::ProcessCpu(kind) | ClockId::ThreadCpu(kind) => Some(Self::Cpu(kind)),
            // The raw and coarse wall clocks have no POSIX-timer mapping.
            ClockId::MonotonicRaw | ClockId::RealtimeCoarse | ClockId::MonotonicCoarse => None,
        }
    }

    fn now(self, sample: &TaskCputime) -> TimerInstant {
        match self {
            Self::Realtime => TimerInstant::Realtime(ktime::realtime()),
            Self::Monotonic => TimerInstant::Monotonic(khal::time::monotonic_time()),
            Self::Boottime => TimerInstant::Boottime(ktime::boottime()),
            Self::Cpu(kind) => TimerInstant::ProcessCpu(ProcessCpuInstant::from_span_since_origin(
                kind.span(sample),
            )),
        }
    }

    fn absolute_deadline(self, value: TimeSpan) -> Option<TimerInstant> {
        match self {
            Self::Realtime => Some(TimerInstant::Realtime(SystemTime::from_unix_parts(
                i64::try_from(value.as_secs()).ok()?,
                value.subsec_nanos(),
            )?)),
            Self::Monotonic => Some(TimerInstant::Monotonic(
                MonotonicInstant::from_span_since_origin(value),
            )),
            Self::Boottime => Some(TimerInstant::Boottime(
                BoottimeInstant::from_span_since_origin(value),
            )),
            Self::Cpu(_) => Some(TimerInstant::ProcessCpu(
                ProcessCpuInstant::from_span_since_origin(value),
            )),
        }
    }

    fn needs_alarm_task(self) -> bool {
        !matches!(self, Self::Cpu(_))
    }
}

#[derive(Clone, Copy)]
enum PosixTimerNotify {
    None,
    Signal {
        signo: Signo,
        target_tid: Option<Tid>,
        value: TimerSigValue,
    },
}

/// The CPU-time domain a POSIX CPU timer reads its clock from, derived (never
/// stored) from its clock kind and target. It routes every sampling and base
/// publication to the process-wide group clock or one thread's per-thread clock,
/// mirroring Linux `CPUCLOCK_PERTHREAD(it_clock) ? task : signal` base selection
/// and `cpu_clock_sample` versus `cpu_clock_sample_group`. A wall-clock timer has
/// no domain.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CpuClockDomain {
    /// The process-wide thread-group clock (`signal_struct.posix_cputimers`).
    Group,
    /// One thread's per-thread clock (`task_struct.posix_cputimers`).
    Thread(Tid),
}

pub(crate) struct PosixTimer {
    _origin: Weak<dyn TimerSignalOrigin>,
    target: TimerSignalTarget,
    record: Option<PreparedTimerRecord>,
    clock: PosixTimerClock,
    /// The thread whose per-thread CPU clocks drive this timer, or `None` when
    /// it is driven by the process-wide group clock. Mirrors Linux
    /// `k_itimer::it.cpu.pid` resolved from `CPUCLOCK_PERTHREAD`: a `Some(tid)`
    /// enqueues the timer into that thread's bases (`task_struct.posix_cputimers`),
    /// a `None` into the group's (`signal_struct.posix_cputimers`). Set once at
    /// `timer_create` and immutable for the timer's life.
    clock_target: Option<Tid>,
    armed_clock: PosixTimerClock,
    spec: ITimer,
    notify: PosixTimerNotify,
    signal_seq: u64,
    pending_signal: bool,
    queued_overrun: u32,
    last_overrun: u32,
    deferred_expirations: u32,
}

/// Narrows a collected expiration count for overrun accounting.
///
/// Overrun counters saturate instead of wrapping: a truncated count bypasses
/// the `i32::MAX` clamp in [`PosixTimer::overrun`] and reports a number far
/// below the real one (`2^32` expirations would even report zero). Linux keeps
/// a wider `it_overrun` internally and clamps only at the ABI boundary, so
/// saturating here preserves that observable behaviour.
fn saturating_overrun(expirations: usize) -> u32 {
    u32::try_from(expirations).unwrap_or(u32::MAX)
}

impl PosixTimer {
    pub(crate) fn new(config: PosixTimerConfig, timer_id: i32, signal_seq: u64) -> Self {
        let notify = match config.notify {
            PosixTimerCreateNotify::None => PosixTimerNotify::None,
            PosixTimerCreateNotify::Signal {
                signo,
                target_tid,
                value,
            } => PosixTimerNotify::Signal {
                signo,
                target_tid,
                value: match value {
                    PosixTimerSigValue::Explicit(value) => value,
                    PosixTimerSigValue::TimerId => TimerSigValue::from_timer_id(timer_id),
                },
            },
        };

        Self {
            _origin: config.origin,
            target: config.target,
            record: config.record,
            clock: config.clock,
            clock_target: config.clock_target,
            armed_clock: config.clock,
            spec: ITimer::default(),
            notify,
            signal_seq,
            pending_signal: false,
            queued_overrun: 0,
            last_overrun: 0,
            deferred_expirations: 0,
        }
    }

    pub(crate) fn snapshot(&self, sample: &TaskCputime) -> (TimeSpan, TimeSpan) {
        self.spec.snapshot(self.armed_clock.now(sample))
    }

    pub(crate) fn settime(
        &mut self,
        absolute: bool,
        interval: TimeSpan,
        value: TimeSpan,
        sample: &TaskCputime,
    ) -> KResult<(TimeSpan, TimeSpan)> {
        let armed_clock = if !absolute && self.clock == PosixTimerClock::Realtime {
            PosixTimerClock::Monotonic
        } else {
            self.clock
        };
        let now = armed_clock.now(sample);
        let deadline = if value.is_zero() {
            None
        } else {
            Some(
                if absolute {
                    armed_clock.absolute_deadline(value)
                } else {
                    now.checked_add(value)
                }
                .ok_or(KError::InvalidInput)?,
            )
        };
        let old = self.snapshot(sample);
        // Snapshot in the old domain before replacing the armed clock.
        self.spec.replace(interval, deadline);
        self.armed_clock = armed_clock;
        self.pending_signal = false;
        self.queued_overrun = 0;
        self.last_overrun = 0;
        self.deferred_expirations = 0;
        Ok(old)
    }

    pub(crate) fn update(&mut self, sample: &TaskCputime) -> usize {
        self.spec.update(self.armed_clock.now(sample))
    }

    pub(crate) fn needs_alarm_task(&self) -> bool {
        self.clock.needs_alarm_task()
    }

    pub(crate) fn is_cpu_clock(&self) -> bool {
        matches!(self.clock, PosixTimerClock::Cpu(_))
    }

    /// The per-thread clock target, mirroring Linux `it.cpu.pid` under
    /// `CPUCLOCK_PERTHREAD`: `Some(tid)` samples that thread's per-thread
    /// clocks, `None` the process-wide group clock. Only meaningful for a CPU
    /// clock; wall-clock timers carry `None`.
    pub(crate) fn clock_target_tid(&self) -> Option<Tid> {
        self.clock_target
    }

    /// Whether this is a CPU timer driven by the process-wide group clock
    /// (Linux `signal_struct.posix_cputimers`), as opposed to a per-thread clock.
    pub(crate) fn is_group_cpu(&self) -> bool {
        self.is_cpu_clock() && self.clock_target.is_none()
    }

    /// Whether this is a CPU timer driven by thread `tid`'s per-thread clocks
    /// (Linux `task_struct.posix_cputimers`).
    pub(crate) fn is_thread_cpu(&self, tid: Tid) -> bool {
        self.is_cpu_clock() && self.clock_target == Some(tid)
    }

    /// The CPU-time domain this timer reads from, or `None` for a wall clock.
    /// Routes every sample and base publication to the group clock or the one
    /// targeted thread's clock.
    pub(crate) fn cpu_sample_domain(&self) -> Option<CpuClockDomain> {
        match self.clock {
            PosixTimerClock::Cpu(_) => Some(match self.clock_target {
                None => CpuClockDomain::Group,
                Some(tid) => CpuClockDomain::Thread(tid),
            }),
            _ => None,
        }
    }

    /// The Linux `CPUCLOCK_*` kind driving this timer, if it is a CPU clock.
    /// The kind value doubles as the CPU-timer base index, matching Linux
    /// `posix_cputimers.bases[]` within whichever scope `clock_target` names.
    pub(crate) fn cpu_clock_base(&self) -> Option<usize> {
        match self.clock {
            PosixTimerClock::Cpu(kind) => Some(kind as usize),
            _ => None,
        }
    }

    pub(crate) fn is_armed(&self) -> bool {
        self.spec.deadline().is_some()
    }

    /// The armed CPU-CPU deadline in scheduler-runtime nanoseconds since
    /// the clock origin, if this is an armed CPU timer (any scope); `None`
    /// otherwise. Consumed by the group and per-thread `cpu_timer_nextevt`.
    pub(crate) fn cpu_deadline_ns(&self) -> Option<u64> {
        self.is_cpu_clock()
            .then(|| self.spec.cpu_deadline_ns())
            .flatten()
    }

    pub(crate) fn arm_deadline(&mut self, owner_pid: Pid) {
        let runtime_deadline = self
            .spec
            .deadline()
            .filter(|_| self.armed_clock.needs_alarm_task());
        self.spec
            .set_alarm(runtime_deadline, runtime_deadline.map(|_| owner_pid));
    }

    pub(crate) fn set_signal_seq(&mut self, signal_seq: u64) {
        self.signal_seq = signal_seq;
    }

    pub(crate) fn invalidate_notifications(&self) {
        if let Some(record) = &self.record {
            record.invalidate_through(self.signal_seq);
        }
    }

    pub(crate) fn cancel_notifications(&self) -> Option<ksignal::TimerSignalCancellation> {
        self.record
            .as_ref()
            .map(|record| record.invalidate(&self.target, self.signal_seq))
    }

    pub(crate) fn signal_seq(&self) -> u64 {
        self.signal_seq
    }

    pub(crate) fn owns_record(&self, record: &PreparedTimerRecord) -> bool {
        self.record
            .as_ref()
            .is_some_and(|owned| owned.same_storage(record))
    }

    pub(crate) fn pending_wake_target(&self) -> Option<(TimerSignalTarget, Signo)> {
        let PosixTimerNotify::Signal { signo, .. } = self.notify else {
            return None;
        };
        self.pending_signal.then(|| (self.target.clone(), signo))
    }

    /// Folds intervals that are already due into the pending notification's
    /// overrun count.
    ///
    /// The notification is dequeued for delivery on the signal path while its
    /// expirations are collected by the alarm task, so an interval can elapse
    /// between the last collection and the delivery. POSIX attributes those
    /// expirations to the most recently delivered notification; leaving them
    /// unaccounted would let the next collection emit a second signal for the
    /// same timer instead of counting an overrun. Without a pending
    /// notification there is nothing to attribute — those expirations belong
    /// to the next notification.
    ///
    /// # Returns
    ///
    /// `true` when the interval schedule advanced, i.e. the caller must re-arm
    /// the alarm for the new deadline: a redundant re-arm re-enqueues an
    /// identical entry in the global alarm heap, which is not de-duplicated.
    pub(crate) fn catch_up_queued_overrun(&mut self, sample: &TaskCputime) -> bool {
        if !self.pending_signal {
            return false;
        }
        let expirations = self.update(sample);
        if expirations == 0 {
            return false;
        }
        self.queued_overrun = self
            .queued_overrun
            .saturating_add(saturating_overrun(expirations));
        true
    }

    pub(crate) fn on_signal_dequeued(&mut self) {
        if !self.pending_signal {
            return;
        }
        self.pending_signal = false;
        self.last_overrun = self.queued_overrun;
        self.queued_overrun = 0;
    }

    pub(crate) fn overrun(&self) -> i32 {
        self.last_overrun.min(i32::MAX as u32) as i32
    }

    /// Test observation of the registered runtime alarm deadline.
    #[cfg(unittest)]
    pub(crate) fn alarm_deadline(&self) -> Option<MonotonicInstant> {
        self.spec.alarm_deadline()
    }

    pub(crate) fn collect_delivery(
        &mut self,
        timer_id: i32,
        expirations: usize,
    ) -> Option<TimerDelivery> {
        let PosixTimerNotify::Signal {
            signo,
            target_tid,
            value,
        } = self.notify
        else {
            return None;
        };

        let expirations = saturating_overrun(expirations);
        if self.pending_signal {
            self.queued_overrun = self.queued_overrun.saturating_add(expirations);
            // Do NOT update last_overrun here: timer_getoverrun must return the
            // overrun frozen at the most recent signal *delivery* (dequeue),
            // not the live pending count.  Writing last_overrun here would let
            // a subsequent collect_delivery (pending_signal == false) overwrite
            // the dequeued value with a fresh `expirations - 1` before the
            // caller reads it — a race that produces overrun == 0 when the
            // alarm task fires at sub-tick precision (1 expiration per fire).
            return None;
        }

        self.deferred_expirations = self.deferred_expirations.saturating_add(expirations);
        if self.deferred_expirations == 0 {
            return None;
        }
        let overrun = self.deferred_expirations.saturating_sub(1);
        let notification = self.record.as_ref()?.prepare(
            signo,
            timer_id,
            overrun.min(i32::MAX as u32) as i32,
            value.raw_bits(),
            self.signal_seq,
            self.spec.is_periodic(),
        )?;
        self.deferred_expirations = 0;
        self.pending_signal = true;
        self.queued_overrun = overrun;
        // last_overrun is intentionally NOT written here.  It is frozen only
        // in on_signal_dequeued (POSIX: timer_getoverrun returns the overrun
        // count for the most recently *delivered* notification).

        let signal = TimerSignal::Posix {
            target: self.target.clone(),
            notification,
        };
        Some(match target_tid {
            Some(tid) => TimerDelivery::Thread { tid, signal },
            None => TimerDelivery::Process(signal),
        })
    }
}

unittest::path_mod_test!(tests, "../ut-tests/posix_timer.rs");
