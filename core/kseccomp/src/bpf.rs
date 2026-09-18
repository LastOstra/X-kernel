// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Classic-BPF interpreter for seccomp filters.
//! This is a compact, self-contained classic-BPF (cBPF) machine over a
//! fixed-size byte snapshot ([`super::SeccompData`]). It implements the
//! instruction subset that Linux permits in seccomp filters
//! (`seccomp_check_filter`), so a filter accepted by Linux will run to a
//! deterministic result here.
//!
//! The machine keeps two registers (`A`, `X`), sixteen scratch memory
//! slots (`M[0..16]`), and a program counter. The only volatile input is
//! the data snapshot; there is no side channel, no heap growth, and every
//! load is bounds-checked against the snapshot.

use super::{SECCOMP_DATA_SIZE, SockFilter};

/// Classic-BPF instruction classes (Linux `linux/bpf_common.h`).
pub const BPF_LD: u16 = 0x00;
pub const BPF_LDX: u16 = 0x01;
pub const BPF_ST: u16 = 0x02;
pub const BPF_STX: u16 = 0x03;
pub const BPF_ALU: u16 = 0x04;
pub const BPF_JMP: u16 = 0x05;
pub const BPF_RET: u16 = 0x06;
pub const BPF_MISC: u16 = 0x07;

/// Size class within a class byte.
pub const BPF_W: u16 = 0x00;
pub const BPF_H: u16 = 0x08;
pub const BPF_B: u16 = 0x10;

/// `BPF_RET|BPF_A`: return the accumulator rather than `K`.
pub const SIZE_A: u16 = 0x10;

/// Addressing modes.
pub const BPF_IMM: u16 = 0x00;
pub const BPF_ABS: u16 = 0x20;
pub const BPF_IND: u16 = 0x40;
pub const BPF_MEM: u16 = 0x60;
pub const BPF_LEN: u16 = 0x80;

/// ALU and jump operators.
pub const BPF_K: u16 = 0x00;
pub const BPF_X: u16 = 0x08;
pub const BPF_ADD: u16 = 0x00;
pub const BPF_SUB: u16 = 0x10;
pub const BPF_MUL: u16 = 0x20;
pub const BPF_DIV: u16 = 0x30;
pub const BPF_OR: u16 = 0x40;
pub const BPF_AND: u16 = 0x50;
pub const BPF_LSH: u16 = 0x60;
pub const BPF_RSH: u16 = 0x70;
pub const BPF_NEG: u16 = 0x80;
pub const BPF_MOD: u16 = 0x90;
pub const BPF_XOR: u16 = 0xa0;
pub const BPF_JA: u16 = 0x00;
pub const BPF_JEQ: u16 = 0x10;
pub const BPF_JGT: u16 = 0x20;
pub const BPF_JGE: u16 = 0x30;
pub const BPF_JSET: u16 = 0x40;
pub const BPF_TAX: u16 = 0x00;
pub const BPF_TXA: u16 = 0x80;

fn class_of(code: u16) -> u16 {
    code & 0x07
}
fn size_of(code: u16) -> u16 {
    code & 0x18
}
fn mode_of(code: u16) -> u16 {
    code & 0xe0
}
fn op_of(code: u16) -> u16 {
    code & 0xf0
}
fn src_of(code: u16) -> u16 {
    code & 0x08
}

/// Loads a big-endian 32-bit word from the snapshot.
///
/// This matches the cBPF classic `BPF_LD|BPF_W|BPF_ABS/IND` semantics
/// described in `Documentation/networking/filter.text`: the packet is the
/// entire `seccomp_data` snapshot, and a load at an offset that cannot be
/// fully satisfied reads zero bytes for the tail.
fn load_word(data: &[u8], offset: usize) -> u32 {
    if offset + 4 > data.len() {
        return 0;
    }
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}

/// Loads a 16-bit word from the snapshot.
fn load_half(data: &[u8], offset: usize) -> u32 {
    if offset + 2 > data.len() {
        return 0;
    }
    u32::from(u16::from_le_bytes(
        data[offset..offset + 2].try_into().unwrap(),
    ))
}

/// Loads a single byte from the snapshot.
fn load_byte(data: &[u8], offset: usize) -> u32 {
    if offset >= data.len() {
        return 0;
    }
    u32::from(data[offset])
}

/// Evaluates a classic-BPF seccomp program against the data snapshot.
///
/// Returns the raw `SECCOMP_RET_*` value that the `RET` instruction
/// produced. Malformed programs (out-of-range jumps, division/modulo by
/// zero, unsupported instructions) halt with the conservative
/// `SECCOMP_FILTER_DEFAULT_RETURN` (`SECCOMP_RET_KILL_THREAD`), matching
/// Linux's behavior of never letting a broken filter silently allow a
/// syscall.
///
/// # Panics
///
/// Panics if `program` is empty (validation must reject it earlier).
pub fn run(program: &[SockFilter], data: &[u8]) -> u32 {
    debug_assert!(!program.is_empty());
    const DEFAULT_RETURN: u32 = super::decision::SECCOMP_RET_KILL_THREAD;

    let mut a: u32 = 0;
    let mut x: u32 = 0;
    let mut mem = [0u32; 16];
    let mut pc: isize = 0;

    // The interpreter is a strict sequential machine that always
    // terminates: jumps reference bounded offsets, and there is no
    // self-modifying state, so the number of steps is bounded by
    // program length. We leave the final bound-check of `pc` to each
    // instruction's `isize` range and rely on the length check below.
    while (0..program.len() as isize).contains(&pc) {
        let insn = &program[pc as usize];
        let code = insn.code;
        let class = class_of(code);
        let k = insn.k;

        match class {
            BPF_LD | BPF_LDX => {
                let size = size_of(code);
                let load = |d: &[u8], offset: usize| match size {
                    BPF_H => load_half(d, offset),
                    BPF_B => load_byte(d, offset),
                    BPF_W => load_word(d, offset),
                    _ => unreachable!("size bits are 3 bits wide"),
                };
                // Absolute load (BPF_ABS): offset is `k` directly.
                if mode_of(code) == BPF_ABS {
                    let value = load(data, k as usize);
                    if class == BPF_LD {
                        a = value;
                    } else {
                        x = value;
                    }
                } else if mode_of(code) == BPF_IND {
                    // Indexed load (BPF_IND): offset is `x + k`.
                    let offset = x.wrapping_add(k);
                    let value = load(data, offset as usize);
                    if class == BPF_LD {
                        a = value;
                    } else {
                        x = value;
                    }
                } else if mode_of(code) == BPF_IMM {
                    if class == BPF_LD {
                        a = k;
                    } else {
                        x = k;
                    }
                } else if mode_of(code) == BPF_MEM {
                    let slot = (k & 0xf) as usize;
                    let value = mem[slot];
                    if class == BPF_LD {
                        a = value;
                    } else {
                        x = value;
                    }
                } else if mode_of(code) == BPF_LEN {
                    // The "length" of the packet is the seccomp_data size.
                    let len = SECCOMP_DATA_SIZE as u32;
                    if class == BPF_LD {
                        a = len;
                    } else {
                        x = len;
                    }
                } else {
                    // Unsupported addressing mode: preserve safety by
                    // denying the syscall.
                    return DEFAULT_RETURN;
                }
            }
            BPF_ST => {
                mem[(k & 0xf) as usize] = a;
            }
            BPF_STX => {
                mem[(k & 0xf) as usize] = x;
            }
            BPF_ALU => {
                let op = op_of(code);
                let rhs = if src_of(code) == BPF_X { x } else { k };
                a = match op {
                    BPF_ADD => a.wrapping_add(rhs),
                    BPF_SUB => a.wrapping_sub(rhs),
                    BPF_MUL => a.wrapping_mul(rhs),
                    BPF_DIV => {
                        if rhs == 0 {
                            return DEFAULT_RETURN;
                        }
                        a.wrapping_div(rhs)
                    }
                    BPF_OR => a | rhs,
                    BPF_AND => a & rhs,
                    BPF_LSH => a.wrapping_shl(rhs),
                    BPF_RSH => a.wrapping_shr(rhs),
                    BPF_NEG => a.wrapping_neg(),
                    BPF_MOD => {
                        if rhs == 0 {
                            return DEFAULT_RETURN;
                        }
                        a.wrapping_rem(rhs)
                    }
                    BPF_XOR => a ^ rhs,
                    _ => return DEFAULT_RETURN,
                };
            }
            BPF_JMP => {
                let op = op_of(code);
                if op == BPF_JA {
                    pc += k as isize;
                    continue;
                }
                let rhs = if src_of(code) == BPF_X { x } else { k };
                let taken = match op {
                    BPF_JEQ => a == rhs,
                    BPF_JGT => a > rhs,
                    BPF_JGE => a >= rhs,
                    BPF_JSET => a & rhs != 0,
                    _ => return DEFAULT_RETURN,
                };
                pc += if taken {
                    insn.jt as isize
                } else {
                    insn.jf as isize
                };
            }
            BPF_RET => {
                // In classic BPF the RET "value source" uses the size bits:
                // `BPF_RET|BPF_A` (0x10) returns A, `BPF_RET|BPF_K` returns K.
                // The full 32-bit value is preserved so the errno/data
                // payload (`SECCOMP_RET_DATA`) survives action decoding.
                return if size_of(code) == SIZE_A { a } else { k };
            }
            BPF_MISC => {
                let op = op_of(code) & !BPF_K;
                match op {
                    BPF_TAX => x = a,
                    BPF_TXA => a = x,
                    _ => return DEFAULT_RETURN,
                }
            }
            _ => return DEFAULT_RETURN,
        }
        pc += 1;
    }

    DEFAULT_RETURN
}

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::vec;

    use super::*;
    use crate::SockFilter;

    fn insn(code: u16, jt: u8, jf: u8, k: u32) -> SockFilter {
        SockFilter { code, jt, jf, k }
    }

    #[test]
    fn immediate_load_and_ret() {
        // A = K(0x1234); RET A
        let program = [
            insn(BPF_LD | BPF_W | BPF_IMM, 0, 0, 0x1234),
            insn(BPF_RET | BPF_K, 0, 0, 0x7fff0000), // RET K -> ALLOW regardless of A
        ];
        assert_eq!(run(&program, &[0; SECCOMP_DATA_SIZE]), 0x7fff0000);
    }

    #[test]
    fn abs_load_from_seccomp_data_nr() {
        // REPLICATE a filter that reads args[1] and rets what it read.
        let mut data = [0u8; SECCOMP_DATA_SIZE];
        // args[1] lives at offset 24 (16 + 8).
        data[24..28].copy_from_slice(&0xabcdef01u32.to_le_bytes());
        // A = W ABS 24 ; RET A
        let program = [
            insn(BPF_LD | BPF_W | BPF_ABS, 0, 0, 24),
            insn(BPF_RET | SIZE_A, 0, 0, 0),
        ];
        assert_eq!(run(&program, &data), 0xabcdef01);
    }

    #[test]
    fn jeq_jump_and_ret_errno() {
        // A = W ABS 0 (syscall nr); if A == 31 (getpid) -> RET ERRNO(1);
        // else RET ALLOW.
        let program = [
            insn(BPF_LD | BPF_W | BPF_ABS, 0, 0, 0),
            insn(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, 31),
            insn(BPF_RET | BPF_K, 0, 0, 0x50001),    // ERRNO(1)
            insn(BPF_RET | BPF_K, 0, 0, 0x7fff0000), // ALLOW
        ];
        let mut data = [0u8; SECCOMP_DATA_SIZE];
        data[0..4].copy_from_slice(&31u32.to_le_bytes());
        assert_eq!(run(&program, &data), 0x50001);
        data[0..4].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(run(&program, &data), 0x7fff0000);
    }

    #[test]
    fn div_by_zero_denies() {
        let program = [
            insn(BPF_LD | BPF_W | BPF_IMM, 0, 0, 10),
            insn(BPF_ALU | BPF_DIV | BPF_K, 0, 0, 0),
            insn(BPF_RET | BPF_K, 0, 0, 0x7fff0000),
        ];
        assert_eq!(run(&program, &[0; SECCOMP_DATA_SIZE]), 0);
    }

    #[test]
    fn out_of_range_load_zero_fills() {
        let program = [
            // A = W ABS 4000 (out of seccomp_data bounds) -> 0
            insn(BPF_LD | BPF_W | BPF_ABS, 0, 0, 4000),
            // RET A
            insn(BPF_RET | SIZE_A, 0, 0, 0),
        ];
        assert_eq!(run(&program, &[0; SECCOMP_DATA_SIZE]), 0);
    }

    #[test]
    fn mem_and_alu() {
        // M[0] = A(5); A = M[0] + X(2); RET A
        let program = [
            insn(BPF_LD | BPF_W | BPF_IMM, 0, 0, 5),
            insn(BPF_ST, 0, 0, 0),
            insn(BPF_LDX | BPF_W | BPF_IMM, 0, 0, 2),
            insn(BPF_LD | BPF_W | BPF_MEM, 0, 0, 0),
            insn(BPF_ALU | BPF_ADD | BPF_X, 0, 0, 0),
            insn(BPF_RET | SIZE_A, 0, 0, 0),
        ];
        assert_eq!(run(&program, &[0; SECCOMP_DATA_SIZE]), 7);
    }

    #[test]
    fn default_deny_on_unsupported_insn() {
        // An unknown jump operator (0x50 is not JEQ/JGT/JGE/JSET/JA) must
        // deny, not crash.
        let program = [
            insn(BPF_JMP | 0x50 | BPF_K, 0, 0, 0), // unsupported jump op
            insn(BPF_RET | BPF_K, 0, 0, 0x7fff0000),
        ];
        assert_eq!(run(&program, &[0; SECCOMP_DATA_SIZE]), 0);
    }
}
