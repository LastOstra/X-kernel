// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use pci_base::{
    FwNodeId, IrqController, IrqTrigger, PciBusRange, PciConfigWindow, PciHostBridge, PciHostCam,
    PciHostRegistry, PciHostRegistryError, PciHostSource, PciIntxKey, PciIntxRoute,
    PciIntxRouteKind, PciWindow, PciWindows,
};

fn host(id: u32) -> PciHostBridge {
    PciHostBridge {
        host_id: Some(FwNodeId::new(id)),
        source: PciHostSource::DeviceTree,
        cam: PciHostCam::Ecam,
        config: PciConfigWindow {
            base: 0x1000,
            size: 0x100,
        },
        bus: PciBusRange {
            start: 0,
            end: 0xff,
        },
        windows: PciWindows::new(),
        swizzle_irq: None,
    }
}

fn swizzle(_host: &PciHostBridge, _key: PciIntxKey) -> Option<PciIntxRoute> {
    None
}

#[test]
fn registry_preserves_order_and_rejects_duplicates() {
    let mut registry = PciHostRegistry::new();
    let mut first = host(1);
    first.swizzle_irq = Some(swizzle);
    registry.register(first).expect("first host");
    assert_eq!(
        registry.primary().expect("primary").host_id,
        Some(FwNodeId::new(1))
    );
    assert_eq!(
        registry.register(host(1)),
        Err(PciHostRegistryError::DuplicateHost)
    );
}

#[test]
fn registry_and_window_capacity_are_bounded() {
    let mut registry = PciHostRegistry::new();
    for id in 0..PciHostRegistry::CAPACITY {
        registry.register(host(id as u32)).expect("host capacity");
    }
    assert_eq!(
        registry.register(host(PciHostRegistry::CAPACITY as u32)),
        Err(PciHostRegistryError::Full)
    );

    let mut windows = PciWindows::new();
    let window = PciWindow {
        cpu_base: 0,
        size: 1,
        prefetchable: false,
    };
    for _ in 0..PciWindows::CAPACITY {
        assert!(windows.push(window));
    }
    assert!(!windows.push(window));
}

#[test]
fn intx_route_keeps_trigger_and_controller_vocabulary() {
    let route = PciIntxRoute {
        kind: PciIntxRouteKind::Hwirq {
            hwirq: 35,
            controller: IrqController::Gic,
        },
        trigger: IrqTrigger::LevelHigh,
    };
    assert_eq!(
        route.kind,
        PciIntxRouteKind::Hwirq {
            hwirq: 35,
            controller: IrqController::Gic,
        }
    );
    assert_eq!(route.trigger, IrqTrigger::LevelHigh);
}
