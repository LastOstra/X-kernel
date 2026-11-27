// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Probe used to observe credential publication ordering.

use alloc::sync::Arc;

use ksync::Mutex;

use crate::Process;

type Probe = fn(&Arc<Process>);

ksync::static_lock! {
static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
}

/// Installs (`Some`) or clears (`None`) the pre-publication probe.
pub(crate) fn set(hook: Option<Probe>) {
    *PROBE.lock() = hook;
}

/// Runs the installed probe after the dumpable store and before publication.
pub(crate) fn run(process: &Arc<Process>) {
    let hook = *PROBE.lock();
    if let Some(hook) = hook {
        hook(process);
    }
}
