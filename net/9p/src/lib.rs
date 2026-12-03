// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

#![no_std]

//! 9P2000.L protocol client objects for `no_std` targets.

extern crate alloc;

mod client;
mod message;
mod protocol;
mod transport;

pub use client::{
    FileAttr, P9Client, P9DirEntry, P9Fid, P9OpenFlags, P9OpenMode, P9SetAttr, P9SetAttrTime,
    P9StatFs,
};
pub use protocol::Qid;
pub use transport::P9Transport;

#[cfg(feature = "fuzz")]
pub mod fuzz {
    //! Pure decode helpers for WFUZZ (not part of the normal client API).

    use alloc::vec::Vec;

    use kerrno::KResult;

    use crate::client::{P9DirEntry, decode_readdir_entries};

    /// Batch walk-component check used by [`crate::P9Fid::walk`]
    /// (`P9_MAXWELEM` cap + per-component `validate_name`).
    ///
    /// Prefer this over exporting `validate_name` alone: after a `/` split the
    /// slash-rejection branch is unreachable, and the walk path always goes
    /// through the batch helper.
    pub fn validate_names(names: &[&str]) -> KResult<()> {
        crate::client::validate_names(names)
    }

    /// Parse a 9P2000.L `RREADDIR` payload with the client decoder.
    pub fn parse_dir_entries_l(data: &[u8]) -> KResult<Vec<P9DirEntry>> {
        decode_readdir_entries(data)
    }

    pub fn read_u8(buf: &[u8], offset: &mut usize) -> KResult<u8> {
        crate::message::read_u8(buf, offset)
    }

    pub fn read_u16(buf: &[u8], offset: &mut usize) -> KResult<u16> {
        crate::message::read_u16(buf, offset)
    }

    pub fn read_u32(buf: &[u8], offset: &mut usize) -> KResult<u32> {
        crate::message::read_u32(buf, offset)
    }

    pub fn read_u64(buf: &[u8], offset: &mut usize) -> KResult<u64> {
        crate::message::read_u64(buf, offset)
    }

    pub fn read_str(buf: &[u8], offset: &mut usize) -> KResult<alloc::string::String> {
        crate::message::read_str(buf, offset)
    }

    pub fn read_qid(buf: &[u8], offset: &mut usize) -> KResult<crate::protocol::Qid> {
        crate::message::read_qid(buf, offset)
    }
}
