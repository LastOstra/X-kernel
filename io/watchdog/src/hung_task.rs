// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Hung-task policy and runtime controls. All callers run in task context.

use kspin::SpinNoPreempt;
use ktask::{TaskInner, WaitQueue, hung_task::HungTask};
use ktime_types::TimeSpan;

kspin::static_lock! {
    static POLICY: SpinNoPreempt<Policy> = SpinNoPreempt::new(Policy::new());
}
static CHANGED: WaitQueue = WaitQueue::new();

#[derive(Clone, Copy)]
struct Policy {
    timeout_secs: u64,
    interval_secs: u64,
    max_tasks: usize,
    warnings_left: i32,
    panic_count: u32,
    detections: u64,
    all_cpu_backtrace: u32,
    /// Linux `hung_task_sys_info` bits this scanner can act on.
    sys_info: u64,
    timing_generation: usize,
}

/// Linux `include/linux/sys_info.h` bits used by hung-task reporting.
const SYS_INFO_TASKS: u64 = 0x1;
const SYS_INFO_LOCKS: u64 = 0x8;
const SYS_INFO_ALL_BT: u64 = 0x40;
const SYS_INFO_BLOCKED_TASKS: u64 = 0x80;
const SYS_INFO_SUPPORTED: u64 =
    SYS_INFO_TASKS | SYS_INFO_LOCKS | SYS_INFO_ALL_BT | SYS_INFO_BLOCKED_TASKS;

impl Policy {
    const fn new() -> Self {
        Self {
            timeout_secs: kbuild_config::HUNG_TASK_TIMEOUT_SECS as u64,
            interval_secs: 0,
            max_tasks: 1 << 22,
            warnings_left: 10,
            panic_count: 0,
            detections: 0,
            all_cpu_backtrace: 0,
            sys_info: 0,
            timing_generation: 0,
        }
    }

    fn period(&self) -> TimeSpan {
        TimeSpan::from_secs(if self.interval_secs == 0 {
            self.timeout_secs
        } else {
            self.interval_secs.min(self.timeout_secs)
        })
    }

    fn update(&mut self, control: Control, value: i64) -> bool {
        const MAX_SECS: i64 = isize::MAX as i64 / kbuild_config::TICKS_PER_SECOND as i64;
        match control {
            Control::Timeout if (0..=MAX_SECS).contains(&value) => self.timeout_secs = value as u64,
            Control::Interval if (0..=MAX_SECS).contains(&value) => {
                self.interval_secs = value as u64
            }
            Control::CheckCount if (0..=i32::MAX as i64).contains(&value) => {
                self.max_tasks = value as usize
            }
            Control::Warnings if (-1..=i32::MAX as i64).contains(&value) => {
                self.warnings_left = value as i32;
            }
            Control::Panic if (0..=i32::MAX as i64).contains(&value) => {
                self.panic_count = value as u32
            }
            Control::AllCpuBacktrace if value == 0 || value == 1 => {
                self.all_cpu_backtrace = value as u32
            }
            Control::SysInfo if value >= 0 && (value as u64) & !SYS_INFO_SUPPORTED == 0 => {
                self.sys_info = value as u64
            }
            Control::DetectCount if value == 0 => self.detections = 0,
            _ => return false,
        }
        if matches!(control, Control::Timeout | Control::Interval) {
            self.timing_generation = self.timing_generation.wrapping_add(1);
        }
        true
    }

    fn note_detection(&mut self, is_fatal: bool) -> bool {
        self.detections = self.detections.saturating_add(1);
        let report = self.warnings_left != 0 || is_fatal;
        if self.warnings_left > 0 {
            self.warnings_left -= 1;
        }
        report
    }
}

/// Numeric controls exported under `/proc/sys/kernel/hung_task_*`.
#[derive(Clone, Copy)]
pub enum Control {
    /// Seconds without observed progress. Zero disables scanning.
    Timeout,
    /// Scan period in seconds. Zero inherits the timeout.
    Interval,
    /// Maximum number of tasks examined per pass.
    CheckCount,
    /// Remaining detailed reports. A write sets the budget. Minus one is unlimited.
    Warnings,
    /// Number of detections in one pass that triggers a panic. Zero continues.
    Panic,
    /// Cumulative detections, including repeat observations. Write zero to reset.
    DetectCount,
    /// Non-zero requests an all-CPU backtrace after a reported scan.
    AllCpuBacktrace,
    /// Extra report bits. Unsupported Linux bits are rejected.
    SysInfo,
}

impl Control {
    /// Returns the current sysctl value.
    pub fn value(self) -> i128 {
        let policy = POLICY.lock();
        match self {
            Self::Timeout => policy.timeout_secs.into(),
            Self::Interval => policy.interval_secs.into(),
            Self::CheckCount => policy.max_tasks as i128,
            Self::Warnings => policy.warnings_left.into(),
            Self::Panic => policy.panic_count.into(),
            Self::DetectCount => policy.detections.into(),
            Self::AllCpuBacktrace => policy.all_cpu_backtrace.into(),
            Self::SysInfo => policy.sys_info.into(),
        }
    }

    /// Applies an authorized task-context update. Returns false for invalid values.
    /// Timing changes wake the scanner even when scanning is disabled.
    pub fn set(self, value: i64) -> bool {
        if !POLICY.lock().update(self, value) {
            return false;
        }
        if matches!(self, Self::Timeout | Self::Interval) {
            CHANGED.notify_one(false);
        }
        true
    }
}

/// Starts the migratable scanner once during primary CPU service initialization.
/// Requires task scheduling, monotonic time and timer service.
pub fn start() {
    ktask::spawn_with_name(run, "khungtaskd".into());
}

fn run() {
    let mut last_scan = khal::time::monotonic_time();
    loop {
        let policy = *POLICY.lock();
        let changed = || POLICY.lock().timing_generation != policy.timing_generation;
        if policy.timeout_secs == 0 {
            ktask::with_expected_wait(|| CHANGED.wait_until(changed));
            continue;
        }
        let elapsed = khal::time::monotonic_time().saturating_duration_since(last_scan);
        if elapsed < policy.period() {
            ktask::with_expected_wait(|| {
                CHANGED.wait_timeout_until(policy.period().saturating_sub(elapsed), changed)
            });
            continue;
        }
        scan(policy);
        last_scan = khal::time::monotonic_time();
    }
}

#[expect(
    clippy::panic,
    reason = "CG-021-no-panic-on-reachable-failure: the privileged hung_task_panic control \
              explicitly requests a fatal stop at the configured detection count"
)]
fn scan(policy: Policy) {
    if ktask::hung_task::is_suspended() {
        return;
    }
    let mut found = 0;
    let warnings_at_start = policy.warnings_left;
    let is_fatal = |found| policy.panic_count != 0 && found >= policy.panic_count;
    ktask::hung_task::visit_overdue(
        TimeSpan::from_secs(policy.timeout_secs),
        policy.max_tasks,
        |hung| {
            found += 1;
            let (report_task, warnings_left) = {
                let mut policy = POLICY.lock();
                let report_task = policy.note_detection(is_fatal(found));
                (report_task, policy.warnings_left)
            };
            if report_task {
                report(&hung);
                if warnings_left == 0 {
                    log::info!(
                        "[hung-task] warning budget exhausted, see kernel.hung_task_warnings"
                    );
                }
            }
        },
    );
    if found == 0 {
        return;
    }
    emit_sys_info(&policy, warnings_at_start != 0 || is_fatal(found));
    if is_fatal(found) {
        panic!("hung_task: {found} blocked tasks");
    }
}

fn emit_sys_info(policy: &Policy, include_report_details: bool) {
    let mut mask = policy.sys_info;
    if include_report_details {
        mask |= SYS_INFO_LOCKS;
        if policy.all_cpu_backtrace != 0 {
            mask |= SYS_INFO_ALL_BT;
        }
    }
    if mask & (SYS_INFO_TASKS | SYS_INFO_BLOCKED_TASKS) != 0 {
        let blocked_only = mask & SYS_INFO_TASKS == 0;
        ktask::hung_task::visit_tracked(|task| {
            if blocked_only && task.state() != ktask::TaskState::Blocked {
                return;
            }
            let mut name = [0; 96];
            log::error!(
                "[hung-task] task={:?} tid={} state={:?}",
                task_name(task, &mut name),
                task.trace_id(),
                task.state()
            );
        });
    }
    if mask & SYS_INFO_ALL_BT != 0 {
        ktask::snapshot::trigger("hung_task");
    }
}

fn report(hung: &HungTask<'_>) {
    let task = hung.task();
    let mut name = [0; 96];
    let name = task_name(task, &mut name);
    log::error!(
        "[hung-task] task={name:?} tid={} blocked for {}s",
        task.trace_id(),
        hung.elapsed.as_secs()
    );
    if let Some(lock) = hung.lock_address {
        log::error!("[hung-task] waiting on lock {lock:#x}");
        hung.visit_possible_holder(|holder| {
            let mut buf = [0; 96];
            log::error!(
                "[hung-task] possible holder={:?} tid={}",
                task_name(holder, &mut buf),
                holder.trace_id()
            );
            if let Some(stack) = ktask::hung_task::saved_blocked_stack(holder) {
                log::error!("[hung-task] possible holder call trace:\n{stack}");
            }
        });
    }
    if let Some(stack) = hung.stack() {
        log::error!("[hung-task] blocked task call trace:\n{stack}");
    } else {
        log::error!("[hung-task] blocked task stack unavailable");
    }
}

fn task_name<'a>(task: &TaskInner, buffer: &'a mut [u8]) -> &'a str {
    let length = task.copy_name(buffer);
    core::str::from_utf8(&buffer[..length]).unwrap_or("<invalid task name>")
}

unittest::path_mod_test!(tests, "../ut-tests/hung_task.rs");
