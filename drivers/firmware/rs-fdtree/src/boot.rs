// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Feature-gated global access to the boot device tree.
//!
//! This module owns only the boot pointer and the validated [`LinuxFdt`]
//! handle. It deliberately contains no device policy, compatible matching or
//! translation rules; the boot path must not become a second device-tree
//! authority.

use lazyinit::LazyInit;

use crate::{FdtError, LinuxFdt};

static FDT: LazyInit<LinuxFdt<'static>> = LazyInit::new();

/// Failure to publish the boot device tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BootError {
    /// The blob did not validate as a flattened device tree.
    BadDeviceTree(FdtError),
}

impl core::fmt::Display for BootError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadDeviceTree(error) => write!(formatter, "bad device tree: {error:?}"),
        }
    }
}

impl core::error::Error for BootError {}

/// Publishes the boot device tree from a raw pointer.
///
/// The handle is published once; a later call validates and returns success
/// without replacing the first tree.
///
/// # Errors
///
/// Returns [`BootError::BadDeviceTree`] when the blob fails
/// [`LinuxFdt::from_ptr`] validation, including a null pointer.
///
/// # Safety
///
/// `ptr` must point to a readable DTB blob that remains accessible and
/// immutable for the rest of the program lifetime.
pub unsafe fn init_from_ptr(ptr: *const u8) -> Result<(), BootError> {
    // SAFETY: The caller guarantees that `ptr` names a readable DTB blob
    // which remains valid for the program lifetime.
    let tree = unsafe { LinuxFdt::from_ptr(ptr) }.map_err(BootError::BadDeviceTree)?;
    FDT.init_once(tree);
    Ok(())
}

/// Returns the boot device tree, or `None` before [`init_from_ptr`] runs.
pub fn fdt() -> Option<&'static LinuxFdt<'static>> {
    FDT.get()
}
