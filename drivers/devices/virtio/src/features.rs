// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Feature bits shared by every virtio device (virtio 1.x spec §2.2/§2.4,
//! names as the spec and the vendor tree spell them). The negotiation
//! channel itself stays the spec's on-wire `u64` bitmap (seam ruling:
//! wrapping it would move the raw, not remove it); this module only ends
//! the bare shifts inside `SUPPORTED_FEATURES` constants.

/// Ring: indirect descriptor tables (spec §2.4.2).
pub(crate) const RING_F_INDIRECT_DESC: u64 = 1 << 28;
/// Ring: used-event/suppress offsets (spec §2.4.2).
pub(crate) const RING_F_EVENT_IDX: u64 = 1 << 29;
/// Virtio 1.x modern device (spec §2.1).
pub(crate) const F_VERSION_1: u64 = 1 << 32;
/// DMA API platform access (spec §2.3.10; the seam's DMA-view gate).
pub(crate) const F_ACCESS_PLATFORM: u64 = 1 << 33;
