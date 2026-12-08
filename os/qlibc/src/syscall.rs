//! Raw native syscall bindings.
//!
//! **This is the ONLY `unsafe` module in qlibc.**  Every other module calls
//! these helpers to cross the kernel boundary, then wraps the result in a
//! safe API.
//!
//! AArch64 uses `svc #1` (syscall number in x8, args in x0-x5, ret in x0);
//! RISC-V uses `ecall` (syscall number in a7=x17, args in a0-a5=x10-x15,
//! ret in a0=x10).  The kernel's RISC-V trap frame re-maps a0-a7 onto the
//! aarch64-style x0-x8 fields, so the call convention matches on both arches.

use core::arch::asm;

// Syscall numbers (must match kernel native dispatch table)
pub(crate) const SYS_MAP_PAGE:              u64 = 1;
pub(crate) const SYS_UNMAP_PAGE:            u64 = 2;
pub(crate) const SYS_IPC_SEND:              u64 = 3;
pub(crate) const SYS_IPC_RECV:              u64 = 4;
pub(crate) const SYS_IPC_CALL:              u64 = 5;
pub(crate) const SYS_CREATE_THREAD:         u64 = 6;
pub(crate) const SYS_EXIT_THREAD:           u64 = 7;
pub(crate) const SYS_REGISTER_LINUX_HANDLER: u64 = 8;
pub(crate) const SYS_LINUX_SYSCALL_DONE:    u64 = 9;
pub(crate) const SYS_YIELD:                 u64 = 10;
pub(crate) const SYS_CONSOLE_WRITE:         u64 = 11;
pub(crate) const SYS_MPROTECT:             u64 = 12;
pub(crate) const SYS_SPAWN:                u64 = 13;
pub(crate) const SYS_CLONE:                u64 = 14;
pub(crate) const SYS_CONSOLE_READ:         u64 = 15;
pub(crate) const SYS_EXEC:                 u64 = 16;
pub(crate) const SYS_WAIT4:                u64 = 17;
pub(crate) const SYS_CREATE_NOTIFICATION:  u64 = 18;
pub(crate) const SYS_NOTIFY_SEND:          u64 = 19;
pub(crate) const SYS_NOTIFY_WAIT:          u64 = 20;
pub(crate) const SYS_IRQ_REGISTER:         u64 = 21;
pub(crate) const SYS_IRQ_ACK:              u64 = 22;
pub(crate) const SYS_IPC_RECV_TIMEOUT:     u64 = 23;
pub(crate) const SYS_IPC_CALL_TIMEOUT:     u64 = 24;

// ---------------------------------------------------------------------------
// Generic syscall helpers (0–6 arguments)
// ---------------------------------------------------------------------------

/// Issue one native syscall with up to 6 arguments.
///
/// The per-architecture `asm!` block is selected by `#[cfg(target_arch)]`.
#[inline(always)]
unsafe fn do_svc(nr: u64, a0: usize, a1: usize, a2: usize,
                 a3: usize, a4: usize, a5: usize) -> usize {
    let ret: usize;
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!(
            "svc #1",
            in("x8") nr,
            in("x0") a0, in("x1") a1, in("x2") a2,
            in("x3") a3, in("x4") a4, in("x5") a5,
            lateout("x0") ret,
        );
    }
    #[cfg(target_arch = "riscv64")]
    unsafe {
        asm!(
            "ecall",
            in("x17") (nr | (1u64 << 63)),
            in("x10") a0, in("x11") a1, in("x12") a2,
            in("x13") a3, in("x14") a4, in("x15") a5,
            lateout("x10") ret,
        );
    }
    ret
}

#[inline(always)]
pub(crate) unsafe fn syscall0(nr: u64) -> usize {
    unsafe { do_svc(nr, 0, 0, 0, 0, 0, 0) }
}

#[inline(always)]
pub(crate) unsafe fn syscall1(nr: u64, a0: usize) -> usize {
    unsafe { do_svc(nr, a0, 0, 0, 0, 0, 0) }
}

#[inline(always)]
pub(crate) unsafe fn syscall2(nr: u64, a0: usize, a1: usize) -> usize {
    unsafe { do_svc(nr, a0, a1, 0, 0, 0, 0) }
}

#[inline(always)]
pub(crate) unsafe fn syscall3(nr: u64, a0: usize, a1: usize, a2: usize) -> usize {
    unsafe { do_svc(nr, a0, a1, a2, 0, 0, 0) }
}

#[inline(always)]
pub(crate) unsafe fn syscall4(nr: u64, a0: usize, a1: usize, a2: usize,
                              a3: usize) -> usize {
    unsafe { do_svc(nr, a0, a1, a2, a3, 0, 0) }
}

#[inline(always)]
pub(crate) unsafe fn syscall5(nr: u64, a0: usize, a1: usize, a2: usize,
                              a3: usize, a4: usize) -> usize {
    unsafe { do_svc(nr, a0, a1, a2, a3, a4, 0) }
}

#[inline(always)]
pub(crate) unsafe fn syscall6(nr: u64, a0: usize, a1: usize, a2: usize,
                              a3: usize, a4: usize, a5: usize) -> usize {
    unsafe { do_svc(nr, a0, a1, a2, a3, a4, a5) }
}

/// Convert a raw isize return to Result<usize, isize>.
/// Returns ≥ 0 → Ok(value), < 0 → Err(-value) (positive errno).
#[inline(always)]
pub(crate) fn to_result(raw: isize) -> Result<usize, isize> {
    if raw >= 0 { Ok(raw as usize) } else { Err(-raw) }
}
