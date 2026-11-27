// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Platform NMI (or pseudo-NMI) interface.
//!
//! # Architecture
//!
//! This module defines the **NMI mode** — whether the platform supports
//! hardware NMI, falls back to pseudo-NMI, or has no NMI at all.  It is
//! deliberately **not** tied to any specific NMI source.  Source‑specific
//! configuration (counter thresholds, event numbers, handler registration)
//! belongs to the source's own subsystem, which implements [`PeriodicNmiSourceIf`]
//! behind a source‑neutral interface.
//!
//! ```text
//!   Consumer (watchdog)
//!     → khal::nmi::enable_periodic_nmi(period_ns, cb)
//!       → PeriodicNmiSourceIf provider (e.g. PMU cycle counter backend)
//!         → source-owned local delivery preparation (per CPU)
//!           → kirq::prepare_percpu_nmi(source descriptor)
//!             → local GIC NMI attribute / pseudo-NMI priority transaction
//!   pmu feature init (kruntime)
//!     → khal::pmu::register_overflow_dispatch(hwirq)
//!       → pmu-only build: kirq::try_register_startup(...)
//!       → PMU as NMI source (nmi-pmu): kirq::register_nmi_startup(...)
//!         → Line-owned RCU action (shared by true NMI and IRQ fallback)
//! ```

use kplat_macros::device_interface;

/// NMI callback type, invoked in NMI context on the current CPU.
pub type NmiCb = fn();

/// Runtime NMI capability reported by the platform.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NmiMode {
    /// True hardware NMI (for example x86 vector 2 or GICv3.3 Superpriority).
    Hardware,
    /// Pseudo-NMI implemented via high-priority IRQ + PMR masking.
    Pseudo,
    /// No NMI support.
    None,
}

/// Static descriptor for the NMI implementation.
#[derive(Clone, Copy, Debug)]
pub struct NmiSourceInfo {
    /// Human-readable name for diagnostics.
    pub name: &'static str,
}

#[device_interface]
pub trait NmiMechanismIf {
    /// System‑wide (once‑per‑boot) NMI initialization.
    ///
    /// Called during `early_driver_init`, after the interrupt controller
    /// distributor has been mapped and initialised. Typically queries
    /// controller‑wide NMI capability (for example, `GICD_TYPER.NMI` on GICv3.3);
    /// source-specific delivery attributes belong to the source backend,
    /// while per-CPU mechanism enablement belongs to `late_init`.
    fn early_init() -> bool;

    /// Per‑CPU NMI initialization.
    ///
    /// Called during `prepare_interrupts` / `prepare_local_interrupts`, after the controller
    /// CPU interface is ready.  Typically configures per‑redistributor
    /// registers and per‑CPU architecture‑level NMI enables (e.g.
    /// `SCTLR_EL1.NMI`, `PSTATE.ALLINT`, `GICR_INMIR`).
    ///
    /// Source‑specific timer / counter setup (e.g. PMU cycle counter
    /// threshold) is **not** done here — it belongs to the source's own
    /// subsystem.
    fn late_init() -> bool;

    /// Current operating NMI mode.
    ///
    /// Source backends use this to select their local delivery preparation.
    fn mode() -> NmiMode;

    /// Returns the static descriptor for this NMI implementation.
    fn info() -> NmiSourceInfo;
}

/// Source‑neutral periodic NMI provider.
///
/// Consumers such as the hardlockup watchdog ask for a periodic NMI through
/// this interface without knowing which hardware source (PMU cycle counter,
/// future sources) generates the events.  The platform implements this trait
/// in the source's own subsystem.
///
/// kiface requires one provider. System source features are mutually exclusive,
/// so only the selected backend provides this interface; the mechanism module
/// neither chooses a producer nor assumes that it is an ordinary IRQ.
#[device_interface]
pub trait PeriodicNmiSourceIf {
    /// Arms this CPU's selected periodic NMI source with period `period_ns`.
    ///
    /// Call on every participating CPU after local timer/interrupt services are
    /// ready, outside NMI. The owner serializes local start/stop/restart. The
    /// source publishes callback storage before starting production and owns
    /// hardware setup, acknowledgment, rollback and stopping. KIRQ owns common
    /// registration/admission/dispatch; a native NMI need not promote an IRQ.
    ///
    /// The consumer runs in NMI context. False reports unsupported hardware,
    /// invalid parameters or an already armed source. PMU sources require their
    /// overflow dispatch registration first. The neighbor-IPI source requires
    /// two CPUs, periods >= 10 ms and working timer IRQs on at least one observer;
    /// sampling may be delayed by one observation interval plus delivery latency.
    fn enable_periodic_nmi(period_ns: u64, handler: NmiCb) -> bool;

    /// Quiesce the calling CPU's periodic NMI source for a terminal stop.
    ///
    /// This is intentionally a one-way lifecycle operation: it stops a
    /// source armed by [`PeriodicNmiSourceIf::enable_periodic_nmi`] without
    /// unregistering its callback or undoing its IRQ/NMI-line configuration.
    /// It is a no-op when the local source was never armed. Callers must be
    /// pinned to the CPU whose source they are stopping and must not attempt
    /// to re-arm that source afterwards.
    fn quiesce_periodic_nmi();

    /// Stops and releases the calling CPU's periodic source for later reuse.
    ///
    /// The owner must serialize this operation against source start and other
    /// users of the same interrupt line. The provider pins the whole local
    /// transaction; task or ordinary IPI context is allowed, NMI is not.
    /// True confirms local production has stopped and callback admission is
    /// closed. Line-backed sources must also complete local controller teardown
    /// before clearing callback storage; a prepared line still needs teardown
    /// when no counter was armed. Native IPI sources can retain hardware NMIs in
    /// flight, with admission closed and permanent callback storage retained.
    /// False retains storage for retry and does not authorize handler removal
    /// or reuse. Unsupported mechanisms and shared Line ownership are rejected
    /// before stopping production.
    ///
    /// This does not broadcast. Line-backed sources retain their shared handler;
    /// the owner must collect successful execution on every participant before
    /// removing it. A restart must prepare and enable local delivery again.
    /// For the neighbor-IPI source, collect successful shutdown on every original
    /// participant before restarting any CPU, draining remote observer callbacks.
    fn shutdown_periodic_nmi() -> bool;
}
