// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 KylinSoft Co., Ltd.

// PSCI SYSTEM_SUSPEND and CPU_OFF share a saved EL1 and FP/SIMD context.
.arch armv8-a+simd
.text
.balign 4
.global arm_suspend
.type arm_suspend, %function
arm_suspend:
    // Unpack the borrowed Request before saving registers in its frame.
    ldp x4, x5, [x0, #32]
    ldp x2, x3, [x0, #16]
    ldp x0, x1, [x0]
    str x18, [x0, #0]
    str x19, [x0, #8]
    str x20, [x0, #16]
    str x21, [x0, #24]
    str x22, [x0, #32]
    str x23, [x0, #40]
    str x24, [x0, #48]
    str x25, [x0, #56]
    str x26, [x0, #64]
    str x27, [x0, #72]
    str x28, [x0, #80]
    str x29, [x0, #88]
    str x30, [x0, #96]
    mrs x9, mair_el1
    str x9, [x0, #104]
    mrs x9, tcr_el1
    str x9, [x0, #112]
    mrs x9, ttbr1_el1
    str x9, [x0, #120]
    mrs x9, ttbr0_el1
    str x9, [x0, #128]
    mrs x9, sctlr_el1
    str x9, [x0, #136]
    mrs x9, vbar_el1
    str x9, [x0, #144]
    mrs x9, tpidr_el1
    str x9, [x0, #152]
    mrs x9, tpidr_el0
    str x9, [x0, #160]
    mrs x9, tpidrro_el0
    str x9, [x0, #168]
    mrs x9, sp_el0
    str x9, [x0, #176]
    mrs x9, cpacr_el1
    str x9, [x0, #184]
    mrs x9, cntkctl_el1
    str x9, [x0, #192]
    mrs x9, contextidr_el1
    str x9, [x0, #200]
    mrs x9, icc_sre_el1
    str x9, [x0, #208]
    mrs x9, icc_pmr_el1
    str x9, [x0, #216]
    mrs x9, icc_igrpen1_el1
    str x9, [x0, #224]
    mrs x9, daif
    str x9, [x0, #264]
    mov x9, sp
    str x9, [x0, #232]
    adr x9, .Lhigh
    str x9, [x0, #240]
    str x3, [x0, #248]
    str x0, [x0, #256]
    mrs x12, cpacr_el1
    orr x9, x12, #(3 << 20)
    msr cpacr_el1, x9
    isb
    stp q0, q1, [x0, #272]
    stp q2, q3, [x0, #304]
    stp q4, q5, [x0, #336]
    stp q6, q7, [x0, #368]
    stp q8, q9, [x0, #400]
    stp q10, q11, [x0, #432]
    stp q12, q13, [x0, #464]
    stp q14, q15, [x0, #496]
    stp q16, q17, [x0, #528]
    stp q18, q19, [x0, #560]
    stp q20, q21, [x0, #592]
    stp q22, q23, [x0, #624]
    stp q24, q25, [x0, #656]
    stp q26, q27, [x0, #688]
    stp q28, q29, [x0, #720]
    stp q30, q31, [x0, #752]
    mrs x9, fpcr
    str x9, [x0, #784]
    mrs x9, fpsr
    str x9, [x0, #792]
    msr cpacr_el1, x12
    isb
    dsb sy
    cbnz x5, .Lsecondary_off
    mov x9, x1
    mov x1, x2
    mov x2, x9
    movz x0, #0xe
    movk x0, #0xc400, lsl #16
    cbz x4, 1f
    hvc #0
    ret
1:  smc #0
    ret
.Lsecondary_off:
    movz x0, #2
    movk x0, #0x8400, lsl #16
    cbz x4, 1f
    hvc #0
    ret
1:  smc #0
    ret
.size arm_suspend, .-arm_suspend

.global arm_resume
.type arm_resume, %function
arm_resume:
    msr daifset, #0xf
    ldr x9, [x0, #104]
    msr mair_el1, x9
    ldr x9, [x0, #112]
    msr tcr_el1, x9
    ldr x9, [x0, #248]
    msr ttbr0_el1, x9
    ldr x9, [x0, #120]
    msr ttbr1_el1, x9
    ldr x10, [x0, #240]
    ldr x11, [x0, #256]
    ldr x9, [x0, #136]
    isb
    tlbi vmalle1
    dsb sy
    isb
    msr sctlr_el1, x9
    isb
    br x10
.Lhigh:
    mov x0, x11
    ldr x9, [x0, #128]
    msr ttbr0_el1, x9
    isb
    ldr x9, [x0, #144]
    msr vbar_el1, x9
    isb
    ldr x9, [x0, #152]
    msr tpidr_el1, x9
    isb
    ldr x9, [x0, #160]
    msr tpidr_el0, x9
    isb
    ldr x9, [x0, #168]
    msr tpidrro_el0, x9
    isb
    ldr x9, [x0, #176]
    msr sp_el0, x9
    isb
    ldr x9, [x0, #184]
    msr cpacr_el1, x9
    isb
    ldr x9, [x0, #192]
    msr cntkctl_el1, x9
    isb
    ldr x9, [x0, #200]
    msr contextidr_el1, x9
    isb
    ldr x9, [x0, #208]
    msr icc_sre_el1, x9
    isb
    ldr x9, [x0, #216]
    msr icc_pmr_el1, x9
    isb
    ldr x9, [x0, #224]
    msr icc_igrpen1_el1, x9
    isb
    tlbi vmalle1
    dsb sy
    isb
    ldr x9, [x0, #232]
    mov sp, x9
    mrs x12, cpacr_el1
    orr x9, x12, #(3 << 20)
    msr cpacr_el1, x9
    isb
    ldp q0, q1, [x0, #272]
    ldp q2, q3, [x0, #304]
    ldp q4, q5, [x0, #336]
    ldp q6, q7, [x0, #368]
    ldp q8, q9, [x0, #400]
    ldp q10, q11, [x0, #432]
    ldp q12, q13, [x0, #464]
    ldp q14, q15, [x0, #496]
    ldp q16, q17, [x0, #528]
    ldp q18, q19, [x0, #560]
    ldp q20, q21, [x0, #592]
    ldp q22, q23, [x0, #624]
    ldp q24, q25, [x0, #656]
    ldp q26, q27, [x0, #688]
    ldp q28, q29, [x0, #720]
    ldp q30, q31, [x0, #752]
    ldr x9, [x0, #784]
    msr fpcr, x9
    ldr x9, [x0, #792]
    msr fpsr, x9
    msr cpacr_el1, x12
    isb
    ldr x18, [x0, #0]
    ldr x19, [x0, #8]
    ldr x20, [x0, #16]
    ldr x21, [x0, #24]
    ldr x22, [x0, #32]
    ldr x23, [x0, #40]
    ldr x24, [x0, #48]
    ldr x25, [x0, #56]
    ldr x26, [x0, #64]
    ldr x27, [x0, #72]
    ldr x28, [x0, #80]
    ldr x29, [x0, #88]
    ldr x30, [x0, #96]
    ldr x9, [x0, #264]
    msr daif, x9
    mov x0, #0
    ret
.size arm_resume, .-arm_resume
