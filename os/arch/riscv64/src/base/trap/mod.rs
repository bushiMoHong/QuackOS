//! RISC-V trap entry and interrupt control.

pub mod consts;
pub mod context;
pub mod handler;
pub mod extensions;
pub mod regs;

pub use context::TrapFrame;
pub use handler::TrapHandler;

use core::arch::global_asm;
use core::mem::{offset_of, size_of};

global_asm!(
    include_str!("trap.S"),
    frame_size = const size_of::<TrapFrame>(),
    epc = const offset_of!(TrapFrame, epc),
    ra = const offset_of!(TrapFrame, ra),
    sp = const offset_of!(TrapFrame, sp),
    gp = const offset_of!(TrapFrame, gp),
    tp = const offset_of!(TrapFrame, tp),
    t0 = const offset_of!(TrapFrame, t0),
    t1 = const offset_of!(TrapFrame, t1),
    t2 = const offset_of!(TrapFrame, t2),
    s0 = const offset_of!(TrapFrame, s0),
    s1 = const offset_of!(TrapFrame, s1),
    a0 = const offset_of!(TrapFrame, a0),
    a1 = const offset_of!(TrapFrame, a1),
    a2 = const offset_of!(TrapFrame, a2),
    a3 = const offset_of!(TrapFrame, a3),
    a4 = const offset_of!(TrapFrame, a4),
    a5 = const offset_of!(TrapFrame, a5),
    a6 = const offset_of!(TrapFrame, a6),
    a7 = const offset_of!(TrapFrame, a7),
    s2 = const offset_of!(TrapFrame, s2),
    s3 = const offset_of!(TrapFrame, s3),
    s4 = const offset_of!(TrapFrame, s4),
    s5 = const offset_of!(TrapFrame, s5),
    s6 = const offset_of!(TrapFrame, s6),
    s7 = const offset_of!(TrapFrame, s7),
    s8 = const offset_of!(TrapFrame, s8),
    s9 = const offset_of!(TrapFrame, s9),
    s10 = const offset_of!(TrapFrame, s10),
    s11 = const offset_of!(TrapFrame, s11),
    t3 = const offset_of!(TrapFrame, t3),
    t4 = const offset_of!(TrapFrame, t4),
    t5 = const offset_of!(TrapFrame, t5),
    t6 = const offset_of!(TrapFrame, t6),
    status = const offset_of!(TrapFrame, status),
    badaddr = const offset_of!(TrapFrame, badaddr),
    cause = const offset_of!(TrapFrame, cause),
);

// ---------------------------------------------------------------------------
// Initialisation
// ---------------------------------------------------------------------------

/// 初始化异常向量表（写 stvec）并初始化 PLIC。
pub unsafe fn init() {
    extern "C" {
        fn __trap_from_kernel();
    }
    // 写入 stvec（低 2 位为 0 表示 direct 模式）
    core::arch::asm!("csrw stvec, {}", in(reg) __trap_from_kernel as *const () as usize);

    extensions::init();
    crate::base::gic::gic_init();
}

// ---------------------------------------------------------------------------
// Interrupt control
// ---------------------------------------------------------------------------

#[inline]
pub unsafe fn irq_enable() {
    regs::irq_enable();
}

#[inline]
pub unsafe fn irq_disable() {
    regs::irq_disable();
}

#[inline]
pub fn irq_disable_and_store() -> u64 {
    regs::irq_disable_and_store()
}

#[inline]
pub unsafe fn irq_restore(flags: u64) {
    regs::irq_restore(flags);
}

#[inline]
pub fn wait_for_interrupt() {
    regs::wait_for_interrupt();
}
