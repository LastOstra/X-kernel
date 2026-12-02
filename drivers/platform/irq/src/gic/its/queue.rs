// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! GICv3 ITS command ring primitives.
//!
//! This module knows only 32-byte commands, CWRITER/CREADR byte offsets and a
//! bounded completion wait. It does not know devids, event IDs, tables or IRQ
//! domains; callers supply the commands and interpret completion.

use core::hint::spin_loop;

use arm_gic_driver::v3::{ITS_COMMAND_SIZE, Its, ItsCommand};

/// ITS command queue size used by the architecture binding.
pub(super) const COMMAND_QUEUE_BYTES: usize = 64 * 1024;
/// Mutable command bytes per ring entry.
pub(super) const COMMAND_BYTES: usize = ITS_COMMAND_SIZE;
/// Bounded CREADR observations for one completion wait.
pub(super) const SYNC_POLL_LIMIT: usize = 10_000;

const CREADR_OFFSET_MASK: u64 = 0x7fff;
const CREADR_STALLED: u64 = 1 << 0;

/// The register side of the queue. Production wraps the mapped ITS frame.
pub(super) trait QueueRegisters {
    /// Publishes the next command byte offset to CWRITER.
    fn write_cwriter(&mut self, byte_offset: usize);
    /// Reads CREADR, including its Stalled bit and 32-byte offset field.
    fn read_creadr(&self) -> u64;
}

/// Failure from a command-ring operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum QueueError {
    /// The supplied ring is not one 64 KiB command queue.
    InvalidRing,
    /// The requested batch cannot fit without overwriting in-flight entries.
    Full,
    /// CREADR.Stalled is set; the queue is latched and must not be reused.
    Stalled { creadr: u64 },
    /// CREADR did not reach the target within the bounded observation budget.
    Timeout {
        target: usize,
        creadr: u64,
        polls: usize,
    },
    /// CREADR moved outside the ring or ahead of published commands.
    Protocol { creadr: u64 },
    /// An earlier timeout/stall/protocol failure latched this queue.
    Faulted,
}

impl QueueRegisters for Its {
    fn write_cwriter(&mut self, byte_offset: usize) {
        Its::write_cwriter(self, byte_offset);
    }

    fn read_creadr(&self) -> u64 {
        Its::creadr(self)
    }
}

/// A single-producer ITS command ring.
///
/// The ring is intentionally not allocated here. A boot-lifetime contiguous
/// `PageRef` is supplied by the table layer; this type owns only its mutable
/// byte view and the register handle.
pub(super) struct CommandQueue<'a, R> {
    regs: R,
    ring: &'a mut [u8],
    write_offset: usize,
    write_abs: usize,
    read_offset: usize,
    read_epoch: usize,
    read_abs: usize,
    faulted: bool,
}

impl<'a, R: QueueRegisters> CommandQueue<'a, R> {
    /// Builds a queue over an exact 64 KiB ring and its register interface.
    pub(super) fn new(regs: R, ring: &'a mut [u8]) -> Result<Self, QueueError> {
        if ring.len() != COMMAND_QUEUE_BYTES {
            return Err(QueueError::InvalidRing);
        }
        Ok(Self {
            regs,
            ring,
            write_offset: 0,
            write_abs: 0,
            read_offset: 0,
            read_epoch: 0,
            read_abs: 0,
            faulted: false,
        })
    }

    /// Whether a timeout, stall or protocol violation has latched the queue.
    pub(super) fn is_faulted(&self) -> bool {
        self.faulted
    }

    /// Publishes an empty CWRITER at boot before any command is queued.
    pub(super) fn reset_cursor(&mut self) {
        self.write_offset = 0;
        self.regs.write_cwriter(0);
    }

    /// Reads the raw CREADR value without modifying queue state.
    pub(super) fn creadr(&self) -> u64 {
        self.regs.read_creadr()
    }

    /// Returns a diagnostic snapshot after observing CREADR.
    pub(super) fn status(&mut self) -> (usize, usize, usize, usize, usize, u64, usize) {
        let creadr = self.creadr();
        (
            self.write_offset,
            self.write_abs,
            self.read_offset,
            self.read_epoch,
            self.read_abs,
            creadr,
            self.ring.len(),
        )
    }

    /// Returns the command ring for byte-level fixtures and QEMU diagnostics.
    #[cfg(unittest)]
    pub(super) fn ring(&self) -> &[u8] {
        self.ring
    }

    /// Appends one batch, publishes CWRITER once, and waits for completion.
    ///
    /// The caller supplies the full command sequence, including any trailing
    /// SYNC. A batch is never partially published: capacity is checked before
    /// the first byte is written.
    pub(super) fn submit(&mut self, commands: &[ItsCommand]) -> Result<(), QueueError> {
        if self.faulted {
            return Err(QueueError::Faulted);
        }
        if commands.is_empty() {
            return Ok(());
        }
        let bytes = commands
            .len()
            .checked_mul(COMMAND_BYTES)
            .ok_or(QueueError::Full)?;
        self.observe_creadr()?;
        let in_flight = self.write_abs.saturating_sub(self.read_abs);
        // Keep one command slot free so CWRITER == CREADR cannot mean both
        // "empty" and "full".
        if bytes
            .checked_add(in_flight)
            .is_none_or(|total| total >= self.ring.len())
        {
            return Err(QueueError::Full);
        }

        for command in commands {
            let start = self.write_offset;
            let end = start + COMMAND_BYTES;
            write_command(&mut self.ring[start..end], *command);
            self.write_offset = end % self.ring.len();
            self.write_abs += COMMAND_BYTES;
        }
        self.regs.write_cwriter(self.write_offset);
        self.wait_through(self.write_abs)
    }

    fn observe_creadr(&mut self) -> Result<u64, QueueError> {
        let creadr = self.regs.read_creadr();
        if creadr & CREADR_STALLED != 0 {
            self.faulted = true;
            return Err(QueueError::Stalled { creadr });
        }
        let offset = ((creadr >> 5) & CREADR_OFFSET_MASK) as usize * COMMAND_BYTES;
        if offset >= self.ring.len() {
            self.faulted = true;
            return Err(QueueError::Protocol { creadr });
        }
        if offset < self.read_offset {
            // CREADR crossed the end of the ring. Its absolute completion
            // counter is the only safe comparison for a wrapped target.
            self.read_epoch = self.read_epoch.saturating_add(self.ring.len());
        }
        let absolute = self.read_epoch.saturating_add(offset);
        if absolute > self.write_abs {
            self.faulted = true;
            return Err(QueueError::Protocol { creadr });
        }
        self.read_offset = offset;
        self.read_abs = absolute;
        Ok(creadr)
    }

    fn wait_through(&mut self, target: usize) -> Result<(), QueueError> {
        let mut last = 0;
        for _ in 0..SYNC_POLL_LIMIT {
            let raw = self.regs.read_creadr();
            if raw & CREADR_STALLED != 0 {
                self.faulted = true;
                return Err(QueueError::Stalled { creadr: raw });
            }
            let offset = ((raw >> 5) & CREADR_OFFSET_MASK) as usize * COMMAND_BYTES;
            if offset >= self.ring.len() {
                self.faulted = true;
                return Err(QueueError::Protocol { creadr: raw });
            }
            if offset < self.read_offset {
                self.read_epoch = self.read_epoch.saturating_add(self.ring.len());
            }
            let absolute = self.read_epoch.saturating_add(offset);
            if absolute > self.write_abs {
                self.faulted = true;
                return Err(QueueError::Protocol { creadr: raw });
            }
            self.read_offset = offset;
            self.read_abs = absolute;
            if self.read_abs >= target {
                return Ok(());
            }
            last = raw;
            spin_loop();
        }
        self.faulted = true;
        Err(QueueError::Timeout {
            target,
            creadr: last,
            polls: SYNC_POLL_LIMIT,
        })
    }
}

fn write_command(dst: &mut [u8], command: ItsCommand) {
    for (index, word) in command.raw().iter().enumerate() {
        dst[index * 8..(index + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
}
