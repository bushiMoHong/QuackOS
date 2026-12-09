//! RISC-V supervisor interrupt control.

use core::arch::asm;

// ---------------------------------------------------------------------------
// 中断开关（sstatus.SIE）
// ---------------------------------------------------------------------------

#[inline]
pub unsafe fn irq_enable() {
    asm!("csrsi sstatus, 2"); // SIE = bit 1
}

#[inline]
pub unsafe fn irq_disable() {
    asm!("csrci sstatus, 2"); // SIE = bit 1
}

#[inline]
fn sstatus_read() -> u64 {
    let flags: usize;
    unsafe { asm!("csrr {}, sstatus", out(reg) flags) };
    flags as u64
}

#[inline]
pub fn irq_disable_and_store() -> u64 {
    let flags = sstatus_read();
    unsafe { irq_disable() };
    flags
}

#[inline]
pub unsafe fn irq_restore(flags: u64) {
    asm!("csrw sstatus, {}", in(reg) flags as usize);
}

#[inline]
pub fn wait_for_interrupt() {
    unsafe { asm!("wfi") };
}
