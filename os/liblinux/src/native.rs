//! Native microkernel syscall bindings via SVC #1.
//!
//! Each function maps to a syscall number in the kernel's native dispatch table.

use core::arch::asm;

// Syscall numbers (must match kernel's native.rs)
const SYS_MAP_PAGE:               u64 = 1;
const SYS_UNMAP_PAGE:             u64 = 2;
const SYS_IPC_SEND:               u64 = 3;
const SYS_IPC_RECV:               u64 = 4;
const SYS_IPC_CALL:               u64 = 5;
const SYS_CREATE_THREAD:          u64 = 6;
const SYS_EXIT_THREAD:            u64 = 7;
const SYS_REGISTER_LINUX_HANDLER: u64 = 8;
const SYS_LINUX_SYSCALL_DONE:     u64 = 9;
const SYS_YIELD:                  u64 = 10;
const SYS_CONSOLE_WRITE:         u64 = 11;
const SYS_MPROTECT:              u64 = 12;
const SYS_CLONE:                 u64 = 14;
const SYS_CONSOLE_READ:          u64 = 15;
const SYS_EXEC:                  u64 = 16;
const SYS_CREATE_NOTIFICATION:   u64 = 18;
const SYS_NOTIFY_SEND:           u64 = 19;
const SYS_NOTIFY_WAIT:           u64 = 20;
const SYS_IRQ_REGISTER:          u64 = 21;
const SYS_IRQ_ACK:               u64 = 22;
const SYS_IPC_RECV_TIMEOUT:      u64 = 23;
const SYS_IPC_CALL_TIMEOUT:      u64 = 24;
const SYS_CSPACE_MINT:           u64 = 25;
const SYS_CSPACE_DERIVE:         u64 = 26;
const SYS_CSPACE_REVOKE:         u64 = 27;
const SYS_CSPACE_MOVE:           u64 = 28;
const SYS_CSPACE_DELETE:         u64 = 29;
const SYS_MONOTONIC_TIME_NS:     u64 = 30;
const SYS_CONSOLE_READ_READY:    u64 = 31;
const SYS_LINUX_REAL_TIMER:      u64 = 32;
const SYS_CHECK_USER_MEMORY:     u64 = 33;
const SYS_RESTORE_SIGNAL_STATE:  u64 = 34;
const SYS_LINUX_CPU_TIMES:        u64 = 35;
const SYS_POLL_CHILD:             u64 = 36;

pub fn monotonic_time_ns() -> u64 {
    unsafe { svc1(SYS_MONOTONIC_TIME_NS, 0, 0, 0, 0) as u64 }
}

/// 发起一次 native syscall（6 个通用参数）。
///
/// AArch64 用 `svc #1`（系统调用号在 x8，参数在 x0-x5，返回值在 x0）；
/// RISC-V 用 `ecall`（系统调用号在 a7=x17，参数在 a0-a5=x10-x15，返回值在 a0=x10）。
#[inline(always)]
unsafe fn do_svc(nr: u64, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> usize {
    let ret: usize;
    #[cfg(target_arch = "aarch64")]
    asm!(
        "svc #1",
        in("x8") nr,
        in("x0") a0, in("x1") a1, in("x2") a2, in("x3") a3, in("x4") a4, in("x5") a5,
        lateout("x0") ret,
    );
    #[cfg(target_arch = "riscv64")]
    asm!(
        "ecall",
        in("x17") (nr | (1u64 << 63)),
        in("x10") a0, in("x11") a1, in("x12") a2, in("x13") a3, in("x14") a4, in("x15") a5,
        lateout("x10") ret,
    );
    ret
}

/// Issue a native (SVC #1) syscall with up to 4 arguments.
/// Returns x0.
#[inline(always)]
pub unsafe fn svc1(nr: u64, a0: usize, a1: usize, a2: usize, a3: usize) -> usize {
    do_svc(nr, a0, a1, a2, a3, 0, 0)
}

/// Issue a native (SVC #1) syscall with 5 arguments.
#[inline(always)]
pub unsafe fn svc1_5(nr: u64, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    do_svc(nr, a0, a1, a2, a3, a4, 0)
}

/// Issue a native (SVC #1) syscall with 6 arguments.
#[inline(always)]
pub unsafe fn svc1_6(nr: u64, a0: usize, a1: usize, a2: usize, a3: usize, a4: usize, a5: usize) -> usize {
    do_svc(nr, a0, a1, a2, a3, a4, a5)
}

// ---------------------------------------------------------------------------
// Public wrappers
// ---------------------------------------------------------------------------

pub unsafe fn map_page(vaddr: usize, prot: usize) -> isize {
    svc1(SYS_MAP_PAGE, vaddr, prot, 0, 0) as isize
}

/// Allocate a zeroed page, with optional replacement of an existing user page.
pub unsafe fn map_new_page(vaddr: usize, prot: usize, replace: bool) -> isize {
    let mode = if replace { 2 } else { 1 };
    svc1(SYS_MAP_PAGE, vaddr, prot, mode, 0) as isize
}

pub unsafe fn unmap_page(vaddr: usize) -> isize {
    svc1(SYS_UNMAP_PAGE, vaddr, 0, 0, 0) as isize
}

pub unsafe fn ipc_send(ch: u32, msg_ptr: usize, msg_len: usize) -> isize {
    svc1(SYS_IPC_SEND, ch as usize, msg_ptr, msg_len, 0) as isize
}

pub unsafe fn ipc_recv(ch: u32, buf_ptr: usize, buf_len: usize) -> isize {
    svc1(SYS_IPC_RECV, ch as usize, buf_ptr, buf_len, 0) as isize
}

pub unsafe fn ipc_call(ch: u32, send_ptr: usize, send_len: usize, recv_buf: usize, recv_len: usize) -> isize {
    svc1_5(SYS_IPC_CALL, ch as usize, send_ptr, send_len, recv_buf, recv_len) as isize
}

pub unsafe fn create_thread(entry_pc: usize, stack_top: usize, arg: usize) -> isize {
    svc1(SYS_CREATE_THREAD, entry_pc, stack_top, arg, 0) as isize
}

pub unsafe fn exit_thread(code: usize) -> ! {
    svc1(SYS_EXIT_THREAD, code, 0, 0, 0);
    loop { asm!("wfi"); }
}

pub fn exit_signal(signo: usize) -> ! {
    unsafe {
        svc1(SYS_EXIT_THREAD, signo, 1, 0, 0);
        loop { asm!("wfi"); }
    }
}

pub unsafe fn register_linux_handler(handler_pc: usize, save_area: usize, stack: usize) -> isize {
    svc1(SYS_REGISTER_LINUX_HANDLER, handler_pc, save_area, stack, 0) as isize
}

pub unsafe fn linux_syscall_done(ret_val: usize) -> ! {
    svc1(SYS_LINUX_SYSCALL_DONE, ret_val, 0, 0, 0);
    loop { asm!("wfi"); }
}

pub unsafe fn enter_signal(signo: usize, state: usize, fp: usize) -> ! {
    svc1(SYS_LINUX_SYSCALL_DONE, signo, state, 1, fp);
    loop { asm!("wfi"); }
}

pub fn restore_signal_state(state: usize, fp: usize) -> Result<(), isize> {
    let result = unsafe { svc1(SYS_RESTORE_SIGNAL_STATE, state, fp, 0, 0) } as isize;
    if result < 0 { Err(-result) } else { Ok(()) }
}

pub fn real_timer(mode: usize, value: u64, interval: u64, output: usize) -> Result<bool, isize> {
    let result = unsafe { svc1(SYS_LINUX_REAL_TIMER, mode, value as usize, interval as usize, output) } as isize;
    if result < 0 { Err(-result) } else { Ok(result != 0) }
}

pub fn check_memory(addr: usize, len: usize, write: bool) -> Result<(), isize> {
    let result = unsafe { svc1(SYS_CHECK_USER_MEMORY, addr, len, usize::from(write), 0) } as isize;
    if result < 0 { Err(-result) } else { Ok(()) }
}

pub fn read_user<T: Copy>(addr: usize) -> Result<T, isize> {
    check_memory(addr, core::mem::size_of::<T>(), false)?;
    Ok(unsafe { (addr as *const T).read_unaligned() })
}

pub fn write_user<T: Copy>(addr: usize, value: T) -> Result<(), isize> {
    check_memory(addr, core::mem::size_of::<T>(), true)?;
    unsafe { (addr as *mut T).write_unaligned(value); }
    Ok(())
}

pub unsafe fn console_write(buf: *const u8, len: usize) -> isize {
    svc1(SYS_CONSOLE_WRITE, buf as usize, len, 0, 0) as isize
}

/// Drain pending UART RX bytes (non-blocking). Returns bytes read, 0 if none.
pub unsafe fn console_read(buf: *mut u8, len: usize) -> isize {
    svc1(SYS_CONSOLE_READ, buf as usize, len, 0, 0) as isize
}

pub fn console_read_ready() -> bool {
    unsafe { svc1(SYS_CONSOLE_READ_READY, 0, 0, 0, 0) != 0 }
}

pub unsafe fn mprotect_page(vaddr: usize, prot: usize) -> isize {
    svc1(SYS_MPROTECT, vaddr, prot, 0, 0) as isize
}

pub unsafe fn yield_cpu() {
    svc1(SYS_YIELD, 0, 0, 0, 0);
}

/// clone(flags, child_sp, parent_tid, child_tid, tls) → child tid in parent, 0 in child
pub unsafe fn clone(flags: usize, child_sp: usize, parent_tid: usize, child_tid: usize, tls: usize) -> isize {
    svc1_5(SYS_CLONE, flags, child_sp, parent_tid, child_tid, tls) as isize
}

/// Replace the process with the main ELF image and its optional interpreter.
pub unsafe fn exec(elf_ptr: usize, elf_len: usize, stack_top: usize, bootinfo_ptr: usize,
                   interp_ptr: usize, interp_len: usize) -> isize {
    svc1_6(SYS_EXEC, elf_ptr, elf_len, stack_top, bootinfo_ptr, interp_ptr, interp_len) as isize
}

pub fn cpu_times() -> Result<[u64; 4], isize> {
    let mut times = [0u64; 4];
    let result = unsafe { svc1(SYS_LINUX_CPU_TIMES, times.as_mut_ptr() as usize, 0, 0, 0) } as isize;
    if result < 0 { Err(-result) } else { Ok(times) }
}

/// Poll for a child's exit. Child TID 0 selects any child.
pub unsafe fn poll_child(tid: usize) -> (isize, usize) {
    let ret: usize;
    let status: usize;
    #[cfg(target_arch = "aarch64")]
    asm!("svc #1", in("x8") SYS_POLL_CHILD, inlateout("x0") tid => ret, lateout("x1") status);
    #[cfg(target_arch = "riscv64")]
    asm!("ecall", in("x17") (SYS_POLL_CHILD | (1u64 << 63)),
         inlateout("x10") tid => ret, lateout("x11") status);
    (ret as isize, status)
}

/// Create a notification object.  Returns NotificationId (>=0) on success,
/// negative errno on failure.
#[inline(always)]
pub unsafe fn create_notification() -> isize {
    svc1(SYS_CREATE_NOTIFICATION, 0, 0, 0, 0) as isize
}

/// Signal (post) a notification.  Wakes a waiter or sets the signaled flag.
/// Returns 0 on success, negative errno on failure.
#[inline(always)]
pub unsafe fn notify_send(nid: u32) -> isize {
    svc1(SYS_NOTIFY_SEND, nid as usize, 0, 0, 0) as isize
}

/// Wait (pend) on a notification until it is signaled.
/// Returns immediately if the notification is already signaled.
/// Returns 0 on success, negative errno on failure.
#[inline(always)]
pub unsafe fn notify_wait(nid: u32) -> isize {
    svc1(SYS_NOTIFY_WAIT, nid as usize, 0, 0, 0) as isize
}

/// Register a hardware IRQ line.  Creates a Notification and returns its ID
/// on success.  Use `notify_wait` to block until the IRQ fires, then call
/// `irq_ack` after handling.
/// Returns notification_id (>=0) on success, negative errno on failure.
#[inline(always)]
pub unsafe fn irq_register(irq_num: u32) -> isize {
    svc1(SYS_IRQ_REGISTER, irq_num as usize, 0, 0, 0) as isize
}

/// Acknowledge (EOI) a hardware IRQ.  Must be called after the IRQ is
/// handled to re-enable the line in the GIC.
/// Returns 0 on success, negative errno on failure.
#[inline(always)]
pub unsafe fn irq_ack(irq_num: u32) -> isize {
    svc1(SYS_IRQ_ACK, irq_num as usize, 0, 0, 0) as isize
}

/// Receive an IPC message with timeout.
/// Returns bytes read on success, -ETIMEDOUT (110) on timeout, negative errno on failure.
#[inline(always)]
pub unsafe fn ipc_recv_timeout(ch: u32, buf_ptr: usize, buf_len: usize, timeout_ms: u32) -> isize {
    svc1(SYS_IPC_RECV_TIMEOUT, ch as usize, buf_ptr, buf_len, timeout_ms as usize) as isize
}

/// Synchronous IPC (send + recv) with timeout on the receive phase.
/// Returns bytes read on success, -ETIMEDOUT (110) on timeout, negative errno on failure.
#[inline(always)]
pub unsafe fn ipc_call_timeout(
    ch: u32, send_ptr: usize, send_len: usize,
    recv_buf: usize, recv_len: usize, timeout_ms: u32,
) -> isize {
    svc1_6(SYS_IPC_CALL_TIMEOUT, ch as usize, send_ptr, send_len, recv_buf, recv_len, timeout_ms as usize) as isize
}

// ---------------------------------------------------------------------------
// CSpace syscall wrappers
// ---------------------------------------------------------------------------

/// Mint a root capability and insert it into the caller's CSpace.
/// cap_type: 0=Untyped, 1=Endpoint, 2=Thread, 3=PageTable, 4=Frame, 5=Notification, 6=CNode
/// Returns cptr on success, negative errno on failure.
#[inline(always)]
pub unsafe fn cspace_mint(obj_id: usize, cap_type: u8, rights: u16) -> isize {
    svc1(SYS_CSPACE_MINT, obj_id, cap_type as usize, rights as usize, 0) as isize
}

/// Derive a child capability with reduced rights.
/// Returns dest_cptr on success, negative errno on failure.
#[inline(always)]
pub unsafe fn cspace_derive(src_cptr: usize, new_rights: u16) -> isize {
    svc1(SYS_CSPACE_DERIVE, src_cptr, new_rights as usize, 0, 0) as isize
}

/// Revoke a capability and all its descendants.
/// Returns 0 on success, negative errno on failure.
#[inline(always)]
pub unsafe fn cspace_revoke(cptr: usize) -> isize {
    svc1(SYS_CSPACE_REVOKE, cptr, 0, 0, 0) as isize
}

/// Move a capability from src slot to dest slot.
/// Returns 0 on success, negative errno on failure.
#[inline(always)]
pub unsafe fn cspace_move(src_cptr: usize, dest_cptr: usize) -> isize {
    svc1(SYS_CSPACE_MOVE, src_cptr, dest_cptr, 0, 0) as isize
}

/// Delete a capability from a CSpace slot.
/// Returns 0 on success, negative errno on failure.
#[inline(always)]
pub unsafe fn cspace_delete(cptr: usize) -> isize {
    svc1(SYS_CSPACE_DELETE, cptr, 0, 0, 0) as isize
}
