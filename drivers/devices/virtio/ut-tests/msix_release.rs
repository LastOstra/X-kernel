// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Private MSI-X ownership tests; configuration accesses use RAM, not hardware.

use alloc::sync::Arc;
use kalloc_types::KBox;
use core::sync::atomic::{AtomicUsize, Ordering};

use driver_os_api::{
    IrqHandler, IrqHandlerToken, IrqResource, IrqTrigger, MsiMessage, ResError, Virq,
};
use unittest::{assert, assert_eq, def_test, TestResult};

use super::*;

struct ReleaseProvider {
    blocked_irq: AtomicUsize,
    attempts: AtomicUsize,
    released: AtomicUsize,
    last_irq: AtomicUsize,
}

impl IrqOp for ReleaseProvider {
    fn request_irq(
        &self,
        _irq: IrqResource,
        _handler: Arc<dyn IrqHandler>,
    ) -> ResResult<IrqHandlerToken> {
        Err(ResError::Unsupported)
    }

    fn release_irq(&self, _irq: IrqResource, _token: IrqHandlerToken) {}

    fn set_irq_enabled(&self, _irq: IrqResource, _enabled: bool) {}

    fn try_free_msix(&self, resource: MsiResource) -> Result<(), (ResError, MsiResource)> {
        self.attempts.fetch_add(1, Ordering::Relaxed);
        self.last_irq
            .store(resource.irq.virq().raw(), Ordering::Relaxed);
        let blocked_irq = self.blocked_irq.load(Ordering::Relaxed);
        if blocked_irq == usize::MAX || blocked_irq == resource.irq.virq().raw() {
            return Err((ResError::Busy, resource));
        }
        self.released.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[expect(
    clippy::allow_attributes,
    reason = "CG-024-lint-exceptions: Dylint lint is unknown to ordinary Clippy"
)]
#[allow(
    unknown_lints,
    std_box_in_kernel_tests,
    reason = "CG-049-no-std-box-in-kernel-tests: portable MSI-X fixture requires static provider \
              and aligned MMIO backing retained through copied accessors; kernel allocator \
              dependencies are forbidden"
)]
fn fixture() -> Option<(
    PciIrqState,
    &'static ReleaseProvider,
    PciConfigAccess,
    DeviceFunction,
)> {
    let Ok(provider_box) = KBox::new(ReleaseProvider {
        blocked_irq: AtomicUsize::new(usize::MAX),
        attempts: AtomicUsize::new(0),
        released: AtomicUsize::new(0),
        last_irq: AtomicUsize::new(0),
    }) else {
        return None;
    };
    let provider = KBox::leak(provider_box);
    let Ok(window_box) = KBox::new([0u32; 64]) else {
        return None;
    };
    let window = KBox::leak(window_box);
    // SAFETY: aligned program-lifetime RAM covers BDF 0 and offsets 0..255.
    // Only this fixture's sequential volatile accesses use the window.
    let mut config = unsafe { PciConfigAccess::new(window.as_mut_ptr().cast(), pci::Cam::MmioCam) };
    let bdf = DeviceFunction {
        bus: 0,
        device: 0,
        function: 0,
    };
    config.write_word(bdf, 0x40, 1 << 31);
    let Ok(common_box) = KBox::new([0u64; 8]) else {
        return None;
    };
    let common = KBox::leak(common_box);
    let common_cfg = VirtioPciCommonCfg::new(core::ptr::NonNull::from(common).cast());
    let msix = PciMsixState {
        common_cfg,
        config,
        cap: MsixCapability {
            cap_offset: 0x40,
            table_size: 2,
            enabled: true,
            function_masked: false,
            table_bar: 0,
            table_offset: 0,
            pba_bar: 0,
            pba_offset: 0,
        },
        bdf,
        irq_provider: provider,
        config_msi: Some(MsiResource::new(
            IrqResource::plain(Virq::new(0x5a32), IrqTrigger::EdgeRising),
            MsiMessage::new(0xfee0_0000, 0x92),
        )),
        msi: MsiResource::new(
            IrqResource::plain(Virq::new(0x5a31), IrqTrigger::EdgeRising),
            MsiMessage::new(0xfee0_0000, 0x91),
        ),
    };
    Some((PciIrqState::new(Some(msix)), provider, config, bdf))
}

#[def_test]
fn configuration_failure_retains_allocation_until_teardown() {
    let Some((mut state, provider, config, bdf)) = fixture() else {
        return TestResult::Failed;
    };
    assert_eq!(
        state.interrupt_mode(),
        virtio_drivers::transport::InterruptMode::Msix
    );
    state.fail();
    state.fail();
    assert_eq!(
        state.interrupt_mode(),
        virtio_drivers::transport::InterruptMode::Disabled
    );
    assert!(state.is_failed());
    assert!(state.msix_mut().is_none());
    assert_eq!(provider.attempts.load(Ordering::Relaxed), 0);
    assert_eq!(config.read_word(bdf, 0x40) & (3 << 30), 1 << 30);

    provider.blocked_irq.store(0, Ordering::Relaxed);
    state.release();
    state.release();
    assert_eq!(provider.released.load(Ordering::Relaxed), 2);
    assert_eq!(provider.last_irq.load(Ordering::Relaxed), 0x5a31);
}

#[def_test]
fn rejected_release_retains_disabled_owner_for_retry() {
    let Some((mut state, provider, config, bdf)) = fixture() else {
        return TestResult::Failed;
    };
    provider.blocked_irq.store(0x5a31, Ordering::Relaxed);
    assert_eq!(state.try_release(), Err(ResError::Busy));
    assert!(state.is_failed());
    assert!(state.msix_mut().is_none());
    assert_eq!(provider.released.load(Ordering::Relaxed), 1);
    assert_eq!(config.read_word(bdf, 0x40) & (3 << 30), 1 << 30);
    let PciIrqState::Failed(Some(msix)) = &state else {
        panic!("lost MSI-X owner")
    };
    assert!(msix.config_msi.is_none());
    assert_eq!(msix.msi.irq.virq().raw(), 0x5a31);
    assert_eq!(msix.msi.message, MsiMessage::new(0xfee0_0000, 0x91));

    state.fail();
    assert_eq!(state.try_release(), Err(ResError::Busy));
    provider.blocked_irq.store(0, Ordering::Relaxed);
    assert_eq!(state.try_release(), Ok(()));
    assert!(state.is_failed());
    assert_eq!(state.try_release(), Ok(()));
    state.release();
    assert_eq!(provider.attempts.load(Ordering::Relaxed), 4);
    assert_eq!(provider.released.load(Ordering::Relaxed), 2);
}

#[def_test]
fn legacy_release_does_not_turn_transport_into_failed_msix() {
    let mut state = PciIrqState::new(None);
    assert_eq!(state.try_release(), Ok(()));
    state.fail();
    assert!(!state.is_failed());
    assert_eq!(
        state.interrupt_mode(),
        virtio_drivers::transport::InterruptMode::Register
    );
}
