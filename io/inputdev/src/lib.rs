// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Input device initialization and access helpers.
#![no_std]

#[macro_use]
extern crate log;
extern crate alloc;

use alloc::{sync::Arc, vec::Vec};

use kclass::{
    ClassDevice, InputDeviceImpl, input_devices as class_input_devices, subscribe_input_available,
};
use ksync::Mutex;
use lazyinit::LazyInit;

static INPUT_DEVICES: LazyInit<Mutex<Vec<ClassDevice<InputDeviceImpl>>>> = LazyInit::new();

/// Initialize the input subsystem with detected devices.
pub fn init_input() {
    info!("Initialize input subsystem...");

    INPUT_DEVICES.init_once(Mutex::new(Vec::new()));

    log::info!("inputdev: pre-scan");
    register_input_devices(class_input_devices());
    log::info!("inputdev: pre-subscribe-available");
    subscribe_input_available(Arc::new(register_input_device));
    log::info!("inputdev: pre-subscribe-removed");
    {
        use kclass::ClassDevice;
        let _probe: Option<()> = None;
        log::info!("inputdev: calling kclass subscribe");
        kclass::subscribe_input_removed(Arc::new(|_removed: ClassDevice<InputDeviceImpl>| {}));
        log::info!("inputdev: subscribe returned");
    }
    {
        log::info!("inputdev: second subscribe probe");
        kclass::subscribe_input_removed(Arc::new(|_removed: ClassDevice<InputDeviceImpl>| {}));
        log::info!("inputdev: second subscribe ok");
    }
    log::info!("inputdev: init done");
}

fn register_input_devices(devices: Vec<ClassDevice<InputDeviceImpl>>) {
    for handle in devices {
        register_input_device(handle);
    }
}

fn register_input_device(handle: ClassDevice<InputDeviceImpl>) {
    if !INPUT_DEVICES.is_inited() {
        return;
    }

    let mut devices = INPUT_DEVICES.lock();
    if devices.iter().any(|device| device.id() == handle.id()) {
        return;
    }

    info!(
        "  input device activated: {:?} (driver={}, {:?})",
        handle.name(),
        handle.driver_name(),
        handle.location(),
    );
    devices.push(handle);
}

fn subscribe_input_unregister() {
    kclass::subscribe_input_removed(Arc::new(|removed| {
        if !INPUT_DEVICES.is_inited() {
            return;
        }
        let class_id = removed.id();
        let mut devs = INPUT_DEVICES.lock();
        if let Some(pos) = devs.iter().position(|h| h.id() == class_id) {
            devs.swap_remove(pos);
            info!("input: unregistered removed device {:?}", class_id);
        }
    }));
}

/// Return a snapshot of all registered input device handles.
pub fn input_devices() -> Vec<ClassDevice<InputDeviceImpl>> {
    INPUT_DEVICES.lock().clone()
}
