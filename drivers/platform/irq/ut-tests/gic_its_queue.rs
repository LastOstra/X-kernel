// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use alloc::{rc::Rc, vec, vec::Vec};
use core::cell::{Cell, RefCell};

use arm_gic_driver::v3::ItsCommand;
use unittest::{assert, assert_eq, def_test};

use super::queue::{
    COMMAND_BYTES, COMMAND_QUEUE_BYTES, CommandQueue, QueueError, QueueRegisters, SYNC_POLL_LIMIT,
};

struct FakeRegs {
    creadr: Cell<u64>,
    cwriter: RefCell<Vec<usize>>,
    advance: Cell<bool>,
}

impl FakeRegs {
    fn new(advance: bool) -> Self {
        Self {
            creadr: Cell::new(0),
            cwriter: RefCell::new(Vec::new()),
            advance: Cell::new(advance),
        }
    }

    fn raw_offset(byte_offset: usize) -> u64 {
        // CREADR.Offset counts 32-byte units; the raw field is that count
        // shifted back into bits [19:5], i.e. the aligned byte offset.
        byte_offset as u64
    }
}

impl QueueRegisters for FakeRegs {
    fn write_cwriter(&mut self, byte_offset: usize) {
        self.cwriter.borrow_mut().push(byte_offset);
        if self.advance.get() {
            self.creadr.set(Self::raw_offset(byte_offset));
        }
    }

    fn read_creadr(&self) -> u64 {
        self.creadr.get()
    }
}

struct SharedRegs(Rc<FakeRegs>);

impl QueueRegisters for SharedRegs {
    fn write_cwriter(&mut self, byte_offset: usize) {
        self.0.cwriter.borrow_mut().push(byte_offset);
        if self.0.advance.get() {
            self.0.creadr.set(FakeRegs::raw_offset(byte_offset));
        }
    }

    fn read_creadr(&self) -> u64 {
        self.0.creadr.get()
    }
}

fn expected(command: ItsCommand) -> [u8; COMMAND_BYTES] {
    let mut bytes = [0u8; COMMAND_BYTES];
    for (index, word) in command.raw().iter().enumerate() {
        bytes[index * 8..(index + 1) * 8].copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

#[def_test]
fn queue_encodes_mapd_mapti_mapc_inv_and_sync_at_32_byte_stride() {
    let mut ring = vec![0u8; COMMAND_QUEUE_BYTES];
    let mut queue = CommandQueue::new(FakeRegs::new(true), &mut ring).unwrap();
    let commands = [
        ItsCommand::mapd(0x1234, 0x5678_9000, 2, true),
        ItsCommand::mapti(0x1234, 7, 0x2007, 3),
        ItsCommand::mapc(3, 0x4000_0000, true),
        ItsCommand::inv(0x1234, 7),
        ItsCommand::sync(0x8000_0000),
    ];
    queue.submit(&commands).unwrap();
    for (index, command) in commands.into_iter().enumerate() {
        let start = index * COMMAND_BYTES;
        assert_eq!(
            &queue.ring()[start..start + COMMAND_BYTES],
            &expected(command),
            "command {index}"
        );
    }
}

#[def_test]
fn queue_rejects_a_whole_batch_that_would_fill_the_ring() {
    let mut ring = vec![0u8; COMMAND_QUEUE_BYTES];
    let mut queue = CommandQueue::new(FakeRegs::new(true), &mut ring).unwrap();
    let commands = vec![ItsCommand::inv(0, 0); 2048];
    assert_eq!(queue.submit(&commands), Err(QueueError::Full));
    assert!(!queue.is_faulted());
}

#[def_test]
fn queue_timeout_latches_and_never_retries_after_a_commit() {
    let mut ring = vec![0u8; COMMAND_QUEUE_BYTES];
    let regs = Rc::new(FakeRegs::new(false));
    let mut queue = CommandQueue::new(SharedRegs(regs.clone()), &mut ring).unwrap();
    assert!(matches!(
        queue.submit(&[ItsCommand::sync(0)]),
        Err(QueueError::Timeout { polls, .. }) if polls == SYNC_POLL_LIMIT
    ));
    assert!(queue.is_faulted());
    let writes = regs.cwriter.borrow().len();
    assert_eq!(
        queue.submit(&[ItsCommand::sync(0)]),
        Err(QueueError::Faulted)
    );
    assert_eq!(regs.cwriter.borrow().len(), writes);
}

#[def_test]
fn queue_stalled_is_an_immediate_latched_failure() {
    let mut ring = vec![0u8; COMMAND_QUEUE_BYTES];
    let regs = Rc::new(FakeRegs::new(true));
    regs.creadr.set(1);
    let mut queue = CommandQueue::new(SharedRegs(regs.clone()), &mut ring).unwrap();
    assert_eq!(
        queue.submit(&[ItsCommand::sync(0)]),
        Err(QueueError::Stalled { creadr: 1 })
    );
    assert!(queue.is_faulted());
    let writes = regs.cwriter.borrow().len();
    assert_eq!(
        queue.submit(&[ItsCommand::sync(0)]),
        Err(QueueError::Faulted)
    );
    assert_eq!(regs.cwriter.borrow().len(), writes);
}

#[def_test]
fn queue_rejects_a_ring_with_the_wrong_size() {
    let mut ring = vec![0u8; COMMAND_BYTES];
    assert!(matches!(
        CommandQueue::new(FakeRegs::new(true), &mut ring),
        Err(QueueError::InvalidRing)
    ));
}

#[def_test]
fn queue_wrap_advances_creadr_epoch_and_returns_to_offset_zero() {
    let mut ring = vec![0u8; COMMAND_QUEUE_BYTES];
    let regs = Rc::new(FakeRegs::new(true));
    let mut queue = CommandQueue::new(SharedRegs(regs.clone()), &mut ring).unwrap();
    let first_batch = vec![ItsCommand::inv(0, 0); 2047];
    queue.submit(&first_batch).unwrap();
    queue.submit(&[ItsCommand::sync(0)]).unwrap();
    assert_eq!(*regs.cwriter.borrow(), vec![65504, 0]);
    assert_eq!(
        &queue.ring()[COMMAND_QUEUE_BYTES - COMMAND_BYTES..],
        &expected(ItsCommand::sync(0))
    );
}
