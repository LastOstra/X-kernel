// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 KylinSoft Co., Ltd.

// SBI SUSP and HSM share a saved supervisor and floating-point context.
.option push
.option arch, +d
// Supervisor Binary Interface extension IDs, encoded as ASCII.
.equ SBI_EXT_SYSTEM_SUSPEND, 0x53555350
.equ SBI_EXT_HART_STATE_MANAGEMENT, 0x48534d
.equ SBI_HART_STOP, 1
.equ SSTATUS_FS_MASK, 0x6000
.text
.balign 4
.global rv_suspend
.type rv_suspend, @function
rv_suspend:
    // Unpack the borrowed Request before saving registers in its frame.
    ld a3, 24(a0)
    ld a2, 16(a0)
    ld a1, 8(a0)
    ld a0, 0(a0)
    sd sp, 0(a0)
    sd ra, 8(a0)
    sd gp, 16(a0)
    sd tp, 24(a0)
    sd s0, 32(a0)
    sd s1, 40(a0)
    sd s2, 48(a0)
    sd s3, 56(a0)
    sd s4, 64(a0)
    sd s5, 72(a0)
    sd s6, 80(a0)
    sd s7, 88(a0)
    sd s8, 96(a0)
    sd s9, 104(a0)
    sd s10, 112(a0)
    sd s11, 120(a0)
    csrr t0, satp
    sd t0, 128(a0)
    csrr t0, stvec
    sd t0, 136(a0)
    csrr t0, sscratch
    sd t0, 144(a0)
    csrr t0, sie
    sd t0, 152(a0)
    csrr t0, sstatus
    sd t0, 160(a0)
    csrr t0, scounteren
    sd t0, 168(a0)
    lla t0, .Ltranslated
    sd t0, 176(a0)
    sd a0, 184(a0)
    csrr t2, sstatus
    li t0, SSTATUS_FS_MASK
    and t0, t2, t0
    beqz t0, .Lfp_saved
    fsd f0, 192(a0)
    fsd f1, 200(a0)
    fsd f2, 208(a0)
    fsd f3, 216(a0)
    fsd f4, 224(a0)
    fsd f5, 232(a0)
    fsd f6, 240(a0)
    fsd f7, 248(a0)
    fsd f8, 256(a0)
    fsd f9, 264(a0)
    fsd f10, 272(a0)
    fsd f11, 280(a0)
    fsd f12, 288(a0)
    fsd f13, 296(a0)
    fsd f14, 304(a0)
    fsd f15, 312(a0)
    fsd f16, 320(a0)
    fsd f17, 328(a0)
    fsd f18, 336(a0)
    fsd f19, 344(a0)
    fsd f20, 352(a0)
    fsd f21, 360(a0)
    fsd f22, 368(a0)
    fsd f23, 376(a0)
    fsd f24, 384(a0)
    fsd f25, 392(a0)
    fsd f26, 400(a0)
    fsd f27, 408(a0)
    fsd f28, 416(a0)
    fsd f29, 424(a0)
    fsd f30, 432(a0)
    fsd f31, 440(a0)
    frcsr t0
    sd t0, 448(a0)
    csrw sstatus, t2
.Lfp_saved:
    bnez a3, .Lsecondary_off
    mv t0, a1
    mv a1, a2
    mv a2, t0
    li a0, 0
    li a6, 0
    li a7, SBI_EXT_SYSTEM_SUSPEND
    ecall
    ret
.balign 4
.Lsecondary_off:
    li a6, SBI_HART_STOP
    li a7, SBI_EXT_HART_STATE_MANAGEMENT
    ecall
    ret
.size rv_suspend, .-rv_suspend

.global rv_resume
.type rv_resume, @function
rv_resume:
    ld t0, 176(a1)
    csrw stvec, t0
    ld t1, 184(a1)
    ld t2, 128(a1)
    sfence.vma
    csrw satp, t2
    jr t0
.balign 4
.Ltranslated:
    sfence.vma
    ld t0, 136(t1)
    csrw stvec, t0
    ld t0, 144(t1)
    csrw sscratch, t0
    ld t0, 152(t1)
    csrw sie, t0
    ld t0, 160(t1)
    csrw sstatus, t0
    ld t0, 168(t1)
    csrw scounteren, t0
    csrr t2, sstatus
    li t0, SSTATUS_FS_MASK
    and t0, t2, t0
    beqz t0, .Lfp_restored
    fld f0, 192(t1)
    fld f1, 200(t1)
    fld f2, 208(t1)
    fld f3, 216(t1)
    fld f4, 224(t1)
    fld f5, 232(t1)
    fld f6, 240(t1)
    fld f7, 248(t1)
    fld f8, 256(t1)
    fld f9, 264(t1)
    fld f10, 272(t1)
    fld f11, 280(t1)
    fld f12, 288(t1)
    fld f13, 296(t1)
    fld f14, 304(t1)
    fld f15, 312(t1)
    fld f16, 320(t1)
    fld f17, 328(t1)
    fld f18, 336(t1)
    fld f19, 344(t1)
    fld f20, 352(t1)
    fld f21, 360(t1)
    fld f22, 368(t1)
    fld f23, 376(t1)
    fld f24, 384(t1)
    fld f25, 392(t1)
    fld f26, 400(t1)
    fld f27, 408(t1)
    fld f28, 416(t1)
    fld f29, 424(t1)
    fld f30, 432(t1)
    fld f31, 440(t1)
    ld t0, 448(t1)
    fscsr t0
    csrw sstatus, t2
.Lfp_restored:
    ld sp, 0(t1)
    ld ra, 8(t1)
    ld gp, 16(t1)
    ld tp, 24(t1)
    ld s0, 32(t1)
    ld s1, 40(t1)
    ld s2, 48(t1)
    ld s3, 56(t1)
    ld s4, 64(t1)
    ld s5, 72(t1)
    ld s6, 80(t1)
    ld s7, 88(t1)
    ld s8, 96(t1)
    ld s9, 104(t1)
    ld s10, 112(t1)
    ld s11, 120(t1)
    li a0, 0
    ret
.size rv_resume, .-rv_resume
.option pop
