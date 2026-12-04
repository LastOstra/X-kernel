// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! The StaticHal zero-hit sentinel.
//!
//! The production assertion ("fallback count is zero in a live run") only
//! means something if the sensor demonstrably moves when the arm is hit.
//! These tests are the positive control: they fire the arm deliberately and
//! require the counter to answer, so a future refactor that drops the
//! `note_static_hal_fallback` calls fails the source-shape pin instead of
//! silently reporting a healthy zero.

use driver_os_api::DmaWindow;
use unittest::{assert, assert_eq, def_test};

use super::*;

#[def_test(serial)]
fn fallback_sentinel_counts_and_resets() {
    reset_static_hal_fallbacks();
    assert_eq!(static_hal_fallback_count(), 0, "clean baseline");

    // Each defensive arm increments exactly once per hit; the warn line is
    // emitted on the first hit only (a nonzero count still proves liveness).
    note_static_hal_fallback("blk");
    assert_eq!(static_hal_fallback_count(), 1, "first hit must be counted");
    note_static_hal_fallback("net");
    note_static_hal_fallback("9p");
    assert_eq!(
        static_hal_fallback_count(),
        3,
        "every arm's hit accumulates on the shared counter"
    );

    reset_static_hal_fallbacks();
    assert_eq!(
        static_hal_fallback_count(),
        0,
        "reset clears the accumulator for the next scenario"
    );
}

#[def_test(serial)]
fn dma_view_identity_gate_rejects_non_identity_window() {
    // The gate is the safety net: a non-identity window must not silently
    // build a backend (it would mean an unmodeled IOMMU/SMMU translation).
    let shifted = DmaWindow::new(0x8000_0000, 0x4000_0000, 0x1_0000)
        .expect("valid sized window");
    let view = view_with_window(shifted);
    assert!(
        dma_backend_from_view(Some(view)).is_err(),
        "a non-identity DMA window must be refused by the identity gate"
    );

    // Positive control for the same path: an identity window is accepted (so
    // the rejection above is the gate working, not a constructor failure).
    let identity = DmaInfo::new(
        0xffff_ffff,
        DmaWindow::IDENTITY,
        true,
    )
    .expect("identity DMA64 view");
    assert!(
        dma_backend_from_view(Some(identity)).is_ok(),
        "the identity window must pass the gate"
    );
}

#[def_test(serial)]
fn non_coherent_identity_view_is_refused_by_the_backend() {
    // The provider performs no cache maintenance for non-coherent devices
    // and refuses them. Every consumer arm must treat that refusal as the
    // signal to degrade to the legacy static HAL — never as a probe error
    // (a hard failure here would strand the device on platforms whose
    // coherency is unproven, where failing safe must still mean working).
    let incoherent =
        DmaInfo::new(0xffff_ffff, DmaWindow::IDENTITY, false).expect("identity window");
    assert!(
        dma_backend_from_view(Some(incoherent)).is_err(),
        "a non-coherent view cannot drive the device-scoped backend"
    );
}

#[def_test(serial)]
fn classifier_degrades_only_refusable_identity_views() {
    // The one degrade rule every consumer arm shares:
    // - no view → defensive arm (Ok(None));
    // - identity view the backend accepts → device-scoped backend;
    // - identity view the backend refuses (non-coherent) → defensive arm;
    // - NON-identity window → Err. The static HAL would program the device
    //   with untranslated global bus addresses, silently bypassing the
    //   firmware-described translation: the probe must fail instead.
    assert!(dma_backend_or_degrade(None).unwrap().is_none());

    let coherent = DmaInfo::new(0xffff_ffff, DmaWindow::IDENTITY, true).expect("identity view");
    assert!(
        dma_backend_or_degrade(Some(coherent)).unwrap().is_some(),
        "a usable identity view must build the device-scoped backend"
    );

    let incoherent =
        DmaInfo::new(0xffff_ffff, DmaWindow::IDENTITY, false).expect("identity view");
    assert!(
        dma_backend_or_degrade(Some(incoherent)).unwrap().is_none(),
        "a non-coherent identity view degrades to the defensive arm"
    );

    let shifted = view_with_window(
        DmaWindow::new(0x8000_0000, 0x4000_0000, 0x1_0000).expect("valid sized window"),
    );
    assert!(
        dma_backend_or_degrade(Some(shifted)).is_err(),
        "a non-identity window must fail the probe, never reach the static HAL"
    );
}

/// Helper: a DmaInfo with a caller-chosen window, the rest fixed.
fn view_with_window(window: DmaWindow) -> DmaInfo {
    DmaInfo::new(0xffff_ffff, window, true).expect("mask is contiguous")
}
