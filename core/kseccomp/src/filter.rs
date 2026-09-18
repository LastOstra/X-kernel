// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Owned seccomp filter programs and their validation.

use alloc::vec::Vec;

use linux_raw_sys::ptrace::sock_filter as SysSockFilter;

use super::{BPF_MAXINSNS, SockFilter};

/// Error returned when a user-supplied filter program is rejected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeccompFilterError {
    /// Program length is zero.
    EmptyProgram,
    /// Program length exceeds `BPF_MAXINSNS`.
    TooManyInstructions,
}

/// An owned, validated classic-BPF seccomp program.
#[derive(Clone, Debug)]
pub struct SeccompFilter {
    instructions: Vec<SockFilter>,
}

impl SeccompFilter {
    /// Copy-validates a set of classic-BPF instructions read from a user's
    /// `sock_fprog`.
    ///
    /// Linux applies `seccomp_check_filter` at this point; the length bound
    /// is the only hard rejection implemented here, matching the `BPF_MAXINSNS`
    /// limit exposed by the kernel.
    ///
    /// # Errors
    ///
    /// Returns [`SeccompFilterError::EmptyProgram`] when `instructions` is
    /// empty and [`SeccompFilterError::TooManyInstructions`] when it exceeds
    /// [`BPF_MAXINSNS`].
    pub fn new(instructions: Vec<SysSockFilter>) -> Result<Self, SeccompFilterError> {
        if instructions.is_empty() {
            return Err(SeccompFilterError::EmptyProgram);
        }
        if instructions.len() > BPF_MAXINSNS {
            return Err(SeccompFilterError::TooManyInstructions);
        }
        Ok(Self { instructions })
    }

    /// Returns the validated instruction stream.
    pub fn instructions(&self) -> &[SockFilter] {
        &self.instructions
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use linux_raw_sys::ptrace::sock_filter as SysSockFilter;

    use super::*;

    fn sf(code: u16, k: u32) -> SysSockFilter {
        SysSockFilter {
            code,
            jt: 0,
            jf: 0,
            k,
        }
    }

    #[test]
    fn rejects_empty() {
        assert!(matches!(
            SeccompFilter::new(vec![]),
            Err(SeccompFilterError::EmptyProgram)
        ));
    }

    #[test]
    fn rejects_too_many() {
        let prog = (0..=BPF_MAXINSNS)
            .map(|_| sf(0x06, 0x7fff_0000))
            .collect::<Vec<_>>();
        assert!(matches!(
            SeccompFilter::new(prog),
            Err(SeccompFilterError::TooManyInstructions)
        ));
    }

    #[test]
    fn accepts_max() {
        let prog = (0..BPF_MAXINSNS)
            .map(|_| sf(0x06, 0x7fff_0000))
            .collect::<Vec<_>>();
        assert!(SeccompFilter::new(prog).is_ok());
    }
}
