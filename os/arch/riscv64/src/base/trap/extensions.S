    .section .text
    .option push
    .option arch, +v

    .globl rv_save_extensions
rv_save_extensions:
    csrrs t0, sstatus, a1
    andi t1, a1, 0x200
    beqz t1, 1f
    csrr t1, vl
    csrr t2, vtype
    csrr t3, vstart
    csrr t4, vcsr
    sd t1, {vl}(a0)
    sd t2, {vtype}(a0)
    sd t3, {vstart}(a0)
    sd t4, {vcsr}(a0)
    csrw vstart, zero
    addi t1, a0, {vectors}
    csrr t2, vlenb
    slli t2, t2, 3
    .irp reg,0,8,16,24
    vs8r.v v\reg, (t1)
    add t1, t1, t2
    .endr
    csrw vstart, t3
1:
    li t1, 0x2000
    and t1, a1, t1
    beqz t1, 2f
    .irp reg,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fsd f\reg, (8*\reg)(a0)
    .endr
    frcsr t1
    sd t1, {fcsr}(a0)
2:
    csrw sstatus, t0
    ret

    .globl rv_restore_extensions
rv_restore_extensions:
    csrrs t0, sstatus, a1
    andi t1, a1, 0x200
    beqz t1, 1f
    csrw vstart, zero
    addi t1, a0, {vectors}
    csrr t2, vlenb
    slli t2, t2, 3
    .irp reg,0,8,16,24
    vl8re8.v v\reg, (t1)
    add t1, t1, t2
    .endr
    ld t1, {vl}(a0)
    ld t2, {vtype}(a0)
    ld t3, {vstart}(a0)
    ld t4, {vcsr}(a0)
    vsetvl zero, t1, t2
    csrw vstart, t3
    csrw vcsr, t4
1:
    li t1, 0x2000
    and t1, a1, t1
    beqz t1, 2f
    .irp reg,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    fld f\reg, (8*\reg)(a0)
    .endr
    ld t1, {fcsr}(a0)
    fscsr t1
2:
    csrw sstatus, t0
    ret
    .option pop
