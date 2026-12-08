# RISC-V 上下文切换。
#
# TaskContext 布局（128 字节，与 aarch64 一致）：
#
#   偏移     内容
#   ------   ------
#   0x00     ra          – 返回地址
#   0x08     s3 (x19)    – 当前线程 TCB 指针（对齐 aarch64 的 x19）
#   0x10     s4 (x20)    – trap frame 指针（对齐 aarch64 的 x20）
#   0x18     s5 (x21)
#   0x20     s6 (x22)
#   0x28     s7 (x23)
#   0x30     s8 (x24)
#   0x38     s9 (x25)
#   0x40     s10 (x26)
#   0x48     s11 (x27)
#   0x50     s0 (x8)
#   0x58     s1 (x9)
#   0x60     s2 (x18)
#   0x68     sstatus.SUM
#   0x70     (reserved)
#   0x78     satp 根页表物理地址（保存时由 satp 转成 PA，恢复时再转回 satp）
#
# 参数：
#   a0 = current_tcb —— 当前线程 TCB（offset 0 保存内核栈指针）
#   a1 = next_task_kernel_stack —— 下一个任务已保存的上下文区
#
# 返回时 a0 = next_sp（thread_trampoline 用它定位 TrapFrame）。

    .section .text
    .globl __switch
__switch:
    # ── 1. 保存当前上下文 ─────────────────────────────────────────────
    addi sp, sp, -128

    sd ra, 0(sp)
    sd s3, 8(sp)
    sd s4, 16(sp)
    sd s5, 24(sp)
    sd s6, 32(sp)
    sd s7, 40(sp)
    sd s8, 48(sp)
    sd s9, 56(sp)
    sd s10, 64(sp)
    sd s11, 72(sp)
    sd s0, 80(sp)
    sd s1, 88(sp)
    sd s2, 96(sp)

    li t0, 1 << 18
    csrr t1, sstatus
    and t1, t1, t0
    sd t1, 104(sp)

    # 保存 satp：转成 PA 存到 0x78（与 elf_loader 写 ttbr0 的格式一致）
    csrr t0, satp
    slli t0, t0, 12          # PA = PPN << 12
    sd t0, 120(sp)           # 0x78

    # 把当前 sp 写入 current_tcb 的 offset 0
    sd sp, 0(a0)

    # ── 2. 恢复下一个上下文 ───────────────────────────────────────────
    mv t2, a1                # t2 = next_sp

    ld ra, 0(t2)
    ld s3, 8(t2)
    ld s4, 16(t2)
    ld s5, 24(t2)
    ld s6, 32(t2)
    ld s7, 40(t2)
    ld s8, 48(t2)
    ld s9, 56(t2)
    ld s10, 64(t2)
    ld s11, 72(t2)
    ld s0, 80(t2)
    ld s1, 88(t2)
    ld s2, 96(t2)

    li t0, 1 << 18
    csrc sstatus, t0
    ld t1, 104(t2)
    csrs sstatus, t1

    # 恢复 satp：从 PA 转回 satp（Sv39 = 8 << 60）
    ld t0, 120(t2)           # 0x78 = PA
    srli t0, t0, 12          # PPN
    li   t1, 8
    slli t1, t1, 60
    or   t0, t0, t1          # satp = MODE | PPN
    csrw satp, t0
    sfence.vma

    # ── 3. 设置新线程环境并返回 ───────────────────────────────────────
    mv a0, t2                # a0 = next_sp（返回给 thread_trampoline）
    addi sp, t2, 128         # sp = 下一个线程的栈顶
    ret
