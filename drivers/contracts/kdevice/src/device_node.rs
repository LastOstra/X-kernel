// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Legacy device-node API, now a facade over the model-agnostic
//! [`devnode`] registry.
//!
//! The !796 surface (`register_device_node`, `subscribe_device_nodes`,
//! the input/drm classes, lifecycle publisher) keeps compiling and its
//! events flow through `devnode`. New subsystems register `DevNodeType`
//! data with `devnode` directly — no framework edits, no closed enums.

use alloc::{format, string::String, sync::Arc, vec::Vec};

use devnode::{DevNode, DevNodeEvent, DevNodeType, bitmap_value};

use crate::{DeviceId, DeviceLocation};

pub type DeviceNode = DevNode;
pub type DeviceNodeEvent = DevNodeEvent;
pub type DeviceNodeCallback = Arc<dyn Fn(DevNodeEvent) + Send + Sync>;
pub type DeviceNodeLifecycleEvent = DevNodeEvent;
pub type DeviceNodeLifecycleCallback = DeviceNodeCallback;

/// `input` subsystem (eventN) node type.
static INPUT_TYPE: DevNodeType =
    DevNodeType::new("input", 13, 64, 32, |index| format!("input/event{index}"));

/// `drm` subsystem (cardN) node type.
static DRM_TYPE: DevNodeType =
    DevNodeType::new("drm", 226, 0, 64, |index| format!("dri/card{index}"));

/// Legacy `InputDeviceNodeId` shape (kept for the kclass bridge).
#[derive(Debug, Clone, Copy)]
pub struct InputDeviceNodeId {
    pub bus_type: u16,
    pub vendor: u16,
    pub product: u16,
    pub version: u16,
}

impl InputDeviceNodeId {
    pub const fn new(bus_type: u16, vendor: u16, product: u16, version: u16) -> Self {
        Self {
            bus_type,
            vendor,
            product,
            version,
        }
    }
}

/// Input capability metadata carried on the node's uevent properties.
pub struct InputDeviceNodeMetadata {
    name: String,
    physical_location: String,
    unique_id: String,
    device_id: InputDeviceNodeId,
    event_types: Vec<u8>,
    event_codes: Vec<(u8, Vec<u8>)>,
}

impl InputDeviceNodeMetadata {
    pub fn new(
        name: String,
        physical_location: String,
        unique_id: String,
        device_id: InputDeviceNodeId,
        event_types: Vec<u8>,
        event_codes: Vec<(u8, Vec<u8>)>,
    ) -> Self {
        Self {
            name,
            physical_location,
            unique_id,
            device_id,
            event_types,
            event_codes,
        }
    }
}

/// The !796 registration shape.
pub enum DeviceNodeClass {
    Input(InputDeviceNodeMetadata),
    Drm,
}

/// Register a legacy input/drm node under `id`.
pub fn register_device_node(
    id: DeviceId,
    class: DeviceNodeClass,
    _name: String,
    driver_name: String,
    location: DeviceLocation,
) {
    let physical = physical_path(location);
    match class {
        DeviceNodeClass::Input(metadata) => {
            let mut properties = Vec::new();
            let dev_id = metadata.device_id;
            properties.push((
                String::from("PRODUCT"),
                format!(
                    "{:x}/{:x}/{:x}/{:x}",
                    dev_id.bus_type, dev_id.vendor, dev_id.product, dev_id.version
                ),
            ));
            properties.push((String::from("NAME"), sanitize(&metadata.name)));
            properties.push((String::from("PHYS"), sanitize(&metadata.physical_location)));
            if !metadata.unique_id.is_empty() {
                properties.push((String::from("UNIQ"), sanitize(&metadata.unique_id)));
            }
            properties.push((String::from("PROP"), String::from("0")));
            properties.push((String::from("EV"), bitmap_value(&metadata.event_types)));
            for (event_type, bits) in &metadata.event_codes {
                if let Some(key) = input_property_name(*event_type) {
                    properties.push((String::from(key), bitmap_value(bits)));
                }
            }
            devnode::publish(
                id.raw(),
                INPUT_TYPE.subsystem,
                INPUT_TYPE.devname(0),
                INPUT_TYPE.device_number(0),
                &format!("{physical}/input"),
                None,
                properties,
                Some(driver_name),
            );
        }
        DeviceNodeClass::Drm => {
            devnode::publish(
                id.raw(),
                DRM_TYPE.subsystem,
                DRM_TYPE.devname(0),
                DRM_TYPE.device_number(0),
                &physical,
                None,
                Vec::new(),
                Some(driver_name),
            );
        }
    }
}

/// Unregister the node published under `id`.
pub fn unregister_device_node(id: DeviceId) {
    devnode::withdraw(id.raw());
}

/// Snapshot of available nodes.
pub fn device_nodes_snapshot() -> Vec<DevNode> {
    devnode::nodes()
}

/// Subscribe to node events (returns the current snapshot).
pub fn subscribe_device_nodes(callback: DeviceNodeCallback) -> Vec<DevNode> {
    devnode::subscribe(callback)
}

/// Install the single uevent lifecycle publisher (boot-order discipline).
pub fn install_device_node_lifecycle_publisher(
    callback: DeviceNodeLifecycleCallback,
) -> Result<(), ()> {
    devnode::install_lifecycle_publisher(callback)
}

fn input_property_name(event_type: u8) -> Option<&'static str> {
    Some(match event_type {
        1 => "KEY",
        2 => "REL",
        3 => "ABS",
        4 => "MSC",
        5 => "SW",
        0x11 => "LED",
        0x12 => "SND",
        0x15 => "FF",
        _ => return None,
    })
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn physical_path(location: DeviceLocation) -> String {
    match location {
        DeviceLocation::Pci {
            segment,
            bus,
            device,
            function,
        } => devnode::physical_path_pci(segment, bus, device, function),
        DeviceLocation::Mmio { base, .. } => format!("platform/{base:x}.mmio"),
        DeviceLocation::FirmwareNode { id } => format!("platform/firmware{id}"),
        DeviceLocation::PlatformStatic { id } => format!("platform/static{id}"),
        DeviceLocation::Bridge { domain } => format!("pci{domain:04x}:00"),
    }
}
