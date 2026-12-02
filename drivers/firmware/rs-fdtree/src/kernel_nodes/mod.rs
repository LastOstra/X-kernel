// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Minimal Linux kernel nodes
pub(crate) mod chosen;
pub(crate) mod dice;
pub(crate) mod idmap;
pub(crate) mod interrupt;
#[cfg(feature = "alloc")]
pub(crate) mod phandle;

pub use chosen::Chosen;
pub use dice::Dice;
pub use idmap::{MapTuple, MapTupleEntry, MapTupleError, MapTupleLayout, map_tuples};
pub use interrupt::InterruptController;
#[cfg(feature = "alloc")]
pub use phandle::NodeIndex;
#[cfg(feature = "fwnode")]
pub use phandle::{PhandleIndex, PhandleReferencer};
