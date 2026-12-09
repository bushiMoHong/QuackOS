# TrapFrame stores native RV64 registers. Offsets come from Rust.
    .section .text
    .globl __trap_from_user
    .globl __trap_from_kernel
    .globl run_user

    .macro save_gprs
    sd ra , {ra}(sp)
    sd gp , {gp}(sp)
    sd tp , {tp}(sp)
    sd t0 , {t0}(sp)
    sd t1 , {t1}(sp)
    sd t2 , {t2}(sp)
    sd s0 , {s0}(sp)
    sd s1 , {s1}(sp)
    sd a0 , {a0}(sp)
    sd a1 , {a1}(sp)
    sd a2 , {a2}(sp)
    sd a3 , {a3}(sp)
    sd a4 , {a4}(sp)
    sd a5 , {a5}(sp)
    sd a6 , {a6}(sp)
    sd a7 , {a7}(sp)
    sd s2 , {s2}(sp)
    sd s3 , {s3}(sp)
    sd s4 , {s4}(sp)
    sd s5 , {s5}(sp)
    sd s6 , {s6}(sp)
    sd s7 , {s7}(sp)
    sd s8 , {s8}(sp)
    sd s9 , {s9}(sp)
    sd s10, {s10}(sp)
    sd s11, {s11}(sp)
    sd t3 , {t3}(sp)
    sd t4 , {t4}(sp)
    sd t5 , {t5}(sp)
    sd t6 , {t6}(sp)
    .endm

    .macro save_csrs
    csrr t0, sepc
    csrr t1, sstatus
    csrr t2, stval
    sd t0, {epc}(sp)
    sd t1, {status}(sp)
    sd t2, {badaddr}(sp)
    csrr t0, scause
    sd t0, {cause}(sp)
    .endm

    .align 2
__trap_from_user:
    csrrw sp, sscratch, sp
    addi sp, sp, -{frame_size}
    save_gprs
    csrr t0, sscratch
    sd t0, {sp}(sp)
    save_csrs

    # Keep FS/VS disabled in the kernel. SUM enables access to syscall buffers.
    li t0, 0x6600
    csrc sstatus, t0
    li t0, 1 << 18
    csrs sstatus, t0
    la t0, __trap_from_kernel
    csrw stvec, t0

    mv a0, sp
    call trap_handler

    addi t0, sp, {frame_size}
    csrw sscratch, t0
    j .Lreturn_user

    .align 2
__trap_from_kernel:
    addi sp, sp, -{frame_size}
    save_gprs
    addi t0, sp, {frame_size}
    sd t0, {sp}(sp)
    save_csrs

    mv a0, sp
    call trap_handler
    j .Lrestore

run_user:
    fence.i
    csrw sscratch, sp
    mv sp, a0
.Lreturn_user:
    la t0, __trap_from_user
    csrw stvec, t0
.Lrestore:
    ld t0, {epc}(sp)
    ld t1, {status}(sp)
    csrw sepc, t0
    csrw sstatus, t1
    ld ra , {ra}(sp)
    ld gp , {gp}(sp)
    ld tp , {tp}(sp)
    ld t0 , {t0}(sp)
    ld t1 , {t1}(sp)
    ld t2 , {t2}(sp)
    ld s0 , {s0}(sp)
    ld s1 , {s1}(sp)
    ld a0 , {a0}(sp)
    ld a1 , {a1}(sp)
    ld a2 , {a2}(sp)
    ld a3 , {a3}(sp)
    ld a4 , {a4}(sp)
    ld a5 , {a5}(sp)
    ld a6 , {a6}(sp)
    ld a7 , {a7}(sp)
    ld s2 , {s2}(sp)
    ld s3 , {s3}(sp)
    ld s4 , {s4}(sp)
    ld s5 , {s5}(sp)
    ld s6 , {s6}(sp)
    ld s7 , {s7}(sp)
    ld s8 , {s8}(sp)
    ld s9 , {s9}(sp)
    ld s10, {s10}(sp)
    ld s11, {s11}(sp)
    ld t3 , {t3}(sp)
    ld t4 , {t4}(sp)
    ld t5 , {t5}(sp)
    ld t6 , {t6}(sp)
    ld sp, {sp}(sp)
    sret
