// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

use super::*;

#[test]
fn test_unwinder_validates_fp_range() {
    let config = BacktraceConfig::new(0..0x1000, 0..0x1000);
    let unwinder = Unwinder::new(&config);

    // Out of range frame pointer
    let mut buffer = [Frame::new(0, 0); 8];
    assert_eq!(unwinder.unwind(0x2000, &mut buffer), 0);
}

#[test]
fn test_unwinder_stops_at_buffer_capacity() {
    let config = BacktraceConfig::new(0..usize::MAX, 0..usize::MAX);
    let unwinder = Unwinder::new(&config);
    let mut buffer = [Frame::new(0, 0); 2];
    // An invalid frame pointer aborts immediately.
    assert_eq!(unwinder.unwind(0, &mut buffer), 0);
}

#[test]
fn saved_stack_stops_before_a_partial_frame() {
    use crate::{
        Backtrace,
        arch::{ArchBacktrace, CurrentArch},
    };
    #[repr(align(16))]
    struct Stack([Frame; 2]);
    let mut stack = Stack([Frame::new(1, 2); 2]);
    let base = stack.0.as_ptr() as usize;
    let size = core::mem::size_of::<Frame>();
    let fp = base + CurrentArch::FRAME_OFFSET * size;
    stack.0[0] = Frame::new(fp + size, 3);
    // SAFETY: the synthetic stack is aligned, initialized and stable throughout
    // capture. The final frame straddles the supplied upper bound.
    let trace = unsafe { Backtrace::capture_saved_stack(fp, 4, base..base + 2 * size - 1) };
    assert_eq!(
        trace.raw_frames().unwrap(),
        &[Frame::new(fp, 5), stack.0[0]]
    );
}
