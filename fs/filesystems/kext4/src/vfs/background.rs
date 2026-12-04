// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Periodic writeback for one mounted filesystem.

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};

use ksync::Mutex;
use ktask::KtaskRef;
use ktime_types::TimeSpan;
use kvfs::SuperBlock;

use super::{ext4_private, into_vfs_err};

const SCAN_INTERVAL: TimeSpan = TimeSpan::from_secs(1);
const BACKLOG_INTERVAL: TimeSpan = TimeSpan::from_millis(100);
const COMMIT_INTERVAL: TimeSpan = TimeSpan::from_secs(5);

pub(super) struct BackgroundWriteback {
    task: Mutex<Option<KtaskRef>>,
    stop: Arc<AtomicBool>,
    pressure: Arc<crate::journal::CheckpointWake>,
}

impl BackgroundWriteback {
    pub(super) fn new(journal: Option<&Arc<crate::journal::MountedJournal>>) -> Self {
        Self {
            task: Mutex::new(None),
            stop: Arc::default(),
            pressure: journal
                .map(|j| j.checkpoint_wake.clone())
                .unwrap_or_default(),
        }
    }

    /// A dedicated task can wait on submission without occupying a workqueue
    /// worker needed by an earlier BIO completion. Sleeping retains no mount.
    pub(super) fn start(&self, sb: &Arc<SuperBlock>) {
        let mount = Arc::downgrade(sb);
        let stop = self.stop.clone();
        let pressure = self.pressure.clone();
        *self.task.lock() = Some(ktask::spawn_with_name(
            move || {
                let mut delay = SCAN_INTERVAL;
                let mut retry_pressure = false;
                loop {
                    let crossed_watermark = ktask::future::idle_service_wait(|| {
                        pressure.wait_for_pressure(delay, &stop)
                    });
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Some(sb) = mount.upgrade() else { break };
                    let prioritize_checkpoint = crossed_watermark || retry_pressure;
                    // Keep the edge across denied lifecycle admission. A busy
                    // persistence owner retries on the backlog timer, without spinning.
                    retry_pressure = prioritize_checkpoint;
                    let progress =
                        sb.background_writeback_with_priority(prioritize_checkpoint, || {
                            let ext4 = ext4_private(&sb)?;
                            let cutoff = (!prioritize_checkpoint).then(|| {
                                ktask::monotonic_time()
                                    .checked_sub(COMMIT_INTERVAL)
                                    .unwrap_or(ktime_types::MonotonicInstant::ORIGIN)
                            });
                            let pending = ext4
                                .writeback(&sb)
                                .background_journal_pass(cutoff)
                                .map_err(into_vfs_err)?;
                            retry_pressure = prioritize_checkpoint && pending;
                            Ok(pending)
                        });
                    delay = match progress {
                        Ok(true) => BACKLOG_INTERVAL,
                        Ok(false) => SCAN_INTERVAL,
                        Err(error) => {
                            sb.writeback_errors().record(error);
                            SCAN_INTERVAL
                        }
                    };
                }
            },
            "kext4-writeback".into(),
        ));
    }

    /// Final shutdown already owns exclusive lifecycle admission. The worker
    /// only tries that lock, so joining here cannot wait on this caller.
    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.pressure.waiters.notify_all(false);
        let task = self.task.lock().take();
        if let Some(task) = task {
            task.join();
        }
    }
}
