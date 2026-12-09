//! liblinux — Linux syscall compatibility layer (LibOS) for QuackOS.
//!
//! Runs as a user-space ELF alongside the Linux binary.  The microkernel
//! reflects all SVC #0 (Linux) syscalls to our handler, which dispatches
//! them and returns the result.  Execution alternates between the Linux
//! binary (doing useful work) and this handler (servicing syscalls).
//!
//! Phase 1: enough syscalls to run a statically-linked musl "hello world".

#![no_std]
#![no_main]

#[path = "../../abi/bootinfo.rs"]
mod bootinfo;
#[path = "../../abi/elf.rs"]
mod elf;
mod errno;
mod fd_table;
mod fs;
mod futex;
mod ipc;
mod loader;
mod misc;
mod mm;
mod native;
mod proc;
mod signal;
mod syscall;
mod task;
mod time;

use bootinfo::BootInfo;
use core::arch::asm;
use core::panic::PanicInfo;
use task::TaskStruct;

// ---------------------------------------------------------------------------
// BootInfo — must match the kernel's definition
// ---------------------------------------------------------------------------

/// Dedicated page shared with the kernel and qlibc.
#[cfg(not(target_arch = "riscv64"))]
const BOOTINFO_ADDR: usize = 0x22b000;
#[cfg(target_arch = "riscv64")]
const BOOTINFO_ADDR: usize = 0x20_0000_0000;

// ---------------------------------------------------------------------------
// Per-process state
// ---------------------------------------------------------------------------

/// Save area for the Linux program's context (34 × u64, filled by the kernel).
#[repr(C)]
struct LinuxContext {
    regs: [u64; 34], // x0-x30, elr, spsr, sp
}

static mut SAVE_AREA: LinuxContext = LinuxContext { regs: [0; 34] };
static mut TASK: Option<TaskStruct> = None;

#[repr(align(16))]
struct HandlerStack([u8; 16 * 1024]);

static mut HANDLER_STACK: HandlerStack = HandlerStack([0; 16 * 1024]);

// ---------------------------------------------------------------------------
// Syscall dispatch
// ---------------------------------------------------------------------------

fn dispatch_linux_syscall(
    task: &mut TaskStruct,
    nr: usize,
    a0: usize, a1: usize, a2: usize,
    a3: usize, a4: usize, a5: usize,
) -> u64 {
    syscall::dispatch(task, nr, a0, a1, a2, a3, a4, a5)
}

// ---------------------------------------------------------------------------
// Linux syscall handler (invoked directly by the kernel after reflection)
// ---------------------------------------------------------------------------

/// Entry point for reflected Linux syscalls.
///
/// The kernel saves the Linux binary's context into `SAVE_AREA`, sets ELR
/// to this function, and does `eret`.  We read the syscall number/args from
/// the save area, dispatch, and call `linux_syscall_done` to resume the
/// Linux binary.
#[no_mangle]
#[allow(static_mut_refs)]
extern "C" fn linux_syscall_handler(_save_area: usize, timer_event: usize) -> ! {
    let saved = unsafe { &mut *(&raw mut SAVE_AREA) };
    let task = unsafe { TASK.as_mut().unwrap() };
    let args: [u64; 6] = saved.regs[..6].try_into().unwrap();
    let args = args.map(|arg| arg as usize);
    let nr = saved.regs[8] as usize;
    let result = if timer_event != 0 {
        // An asynchronous upcall has no syscall return value.
        saved.regs[0] as usize
    } else {
        match nr {
            132 => syscall::status(signal::sigaltstack(task, args[0], args[1], saved.regs[33])) as usize,
            139 => signal::sigreturn(task, saved),
            nr => dispatch_linux_syscall(task, nr, args[0], args[1], args[2], args[3], args[4], args[5]) as usize,
        }
    };
    let restartable = timer_event == 0 && result as isize == -errno::EINTR && matches!(nr, 63 | 260);
    if let Some(entry) = signal::deliver(task, saved, result, restartable) {
        unsafe { native::enter_signal(entry.signo, entry.extensions, entry.fp); }
    }
    unsafe { native::linux_syscall_done(result); }
}

/// Copy the initial strings above argc, argv, envp and the auxiliary vector.
unsafe fn build_initial_stack(sp: usize, info: &BootInfo) {
    let mut string_sp = sp + 2 * 4096;
    let mut slot = (sp as *mut usize).add(1);
    let argc = info.argc.min(128) as usize;
    for arg in info.argv_buf.split(|&byte| byte == 0).take(argc) {
        slot.write(push_stack_string(&mut string_sp, arg));
        slot = slot.add(1);
    }
    slot.write(0);
    slot = slot.add(1);
    (sp as *mut usize).write(argc);

    let env_size = info.env_size.min(info.env.len());
    if env_size > 0 {
        for env in info.env[..env_size - 1].split(|&byte| byte == 0).take(128) {
            slot.write(push_stack_string(&mut string_sp, env));
            slot = slot.add(1);
        }
    }
    slot.write(0);
    slot = slot.add(1);

    let path_len = info.exec_path.iter().position(|&byte| byte == 0).unwrap_or(info.exec_path.len());
    let execfn = push_stack_string(&mut string_sp, &info.exec_path[..path_len]);
    // Startup bytes for libc's stack canary.
    let random_bytes = [
        0x7f, 0x3a, 0x91, 0x4e, 0x56, 0xb8, 0x2c, 0x0d,
        0xe1, 0xf5, 0x48, 0x37, 0xaa, 0x9b, 0x6c, 0x12,
    ];
    string_sp -= random_bytes.len();
    core::ptr::copy_nonoverlapping(random_bytes.as_ptr(), string_sp as *mut u8, random_bytes.len());

    let auxv = [
        (3, info.phdr_addr),         // AT_PHDR
        (4, info.phent_size),        // AT_PHENT
        (5, info.phnum),             // AT_PHNUM
        (6, 4096),                  // AT_PAGESZ
        (7, info.interpreter_base), // AT_BASE
        (9, info.program_entry),    // AT_ENTRY
        (11, 1000),                 // AT_UID
        (12, 1000),                 // AT_EUID
        (13, 1000),                 // AT_GID
        (14, 1000),                 // AT_EGID
        (16, 0),                    // AT_HWCAP
        (17, time::CLOCK_TICKS_PER_SEC), // AT_CLKTCK
        (23, 0),                    // AT_SECURE
        (25, string_sp as u64),     // AT_RANDOM
        (31, execfn as u64),        // AT_EXECFN
        (0, 0),                     // AT_NULL
    ];
    for (key, value) in auxv {
        slot.write(key);
        slot.add(1).write(value as usize);
        slot = slot.add(2);
    }
}

unsafe fn push_stack_string(sp: &mut usize, bytes: &[u8]) -> usize {
    *sp -= bytes.len() + 1;
    let dst = *sp as *mut u8;
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
    dst.add(bytes.len()).write(0);
    *sp
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn _start() -> ! {
    // Read BootInfo (written by the kernel at a fixed address).
    let bootinfo = unsafe { &*(BOOTINFO_ADDR as *const BootInfo) };

    // Initialise per-process state.
    unsafe { TASK = Some(TaskStruct::new(bootinfo.brk as usize)); }
    // Restore CWD from BootInfo (preserved across exec)
    if let Some(ref mut task) = unsafe { TASK.as_mut() } {
        task.signals.restore_exec(bootinfo);
        let cwd_len = bootinfo.cwd.iter().position(|&b| b == 0).unwrap_or(0);
        if cwd_len > 0 {
            task.cwd = [0u8; 256];
            task.cwd[..cwd_len.min(255)].copy_from_slice(&bootinfo.cwd[..cwd_len.min(255)]);
        }
    }

    let entry = if bootinfo.interpreter_entry != 0 {
        bootinfo.interpreter_entry
    } else {
        bootinfo.program_entry
    } as usize;
    let sp = bootinfo.stack_top as usize - 4 * 4096;

    // Keep the initial Linux stack below liblinux's bootstrap stack.
    unsafe { build_initial_stack(sp, bootinfo); }

    // An interval timer can survive exec. Enable upcalls after the new task
    // and its Linux stack are ready to receive a signal.
    let handler_pc = linux_syscall_handler as *const () as usize;
    let save_area_ptr = (&raw const SAVE_AREA) as *const LinuxContext as usize;
    let handler_sp = unsafe { (&raw mut HANDLER_STACK.0) as usize } + core::mem::size_of::<HandlerStack>();
    unsafe { native::register_linux_handler(handler_pc, save_area_ptr, handler_sp); }

    // Enter the Linux program with the register state execve() guarantees:
    // all GPRs zeroed.  glibc's _start treats x0 as rtld_fini and registers
    // any non-NULL value with atexit — a stale stack pointer here makes
    // exit() branch to the stack and fault.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        asm!(
            "mov sp, x0",
            "mov x0,  xzr",
            "mov x1,  xzr",
            "mov x2,  xzr",
            "mov x3,  xzr",
            "mov x4,  xzr",
            "mov x5,  xzr",
            "mov x6,  xzr",
            "mov x7,  xzr",
            "mov x8,  xzr",
            "mov x9,  xzr",
            "mov x10, xzr",
            "mov x11, xzr",
            "mov x12, xzr",
            "mov x13, xzr",
            "mov x14, xzr",
            "mov x15, xzr",
            "mov x17, xzr",
            "mov x18, xzr",
            "mov x19, xzr",
            "mov x20, xzr",
            "mov x21, xzr",
            "mov x22, xzr",
            "mov x23, xzr",
            "mov x24, xzr",
            "mov x25, xzr",
            "mov x26, xzr",
            "mov x27, xzr",
            "mov x28, xzr",
            "mov x29, xzr",
            "mov x30, xzr",
            "br  x16",
            in("x0") sp,
            in("x16") entry,
            options(noreturn)
        );
        #[cfg(target_arch = "riscv64")]
        asm!(
            "mv sp, x10",   // sp = 栈指针（来自 a0）
            "mv x10, x0",   // a0 = 0（rtld_fini）
            "mv x11, x0",   // a1 = 0
            "mv x12, x0",   // a2 = 0
            "mv x13, x0",   // a3 = 0
            "mv x14, x0",   // a4 = 0
            "mv x15, x0",   // a5 = 0
            "mv x17, x0",   // a7 = 0
            "mv x1,  x0",   // ra = 0
            "mv x3,  x0",   // gp = 0
            "mv x4,  x0",   // tp = 0
            "mv x5,  x0",   // t0 = 0
            "mv x6,  x0",   // t1 = 0
            "mv x7,  x0",   // t2 = 0
            "mv x8,  x0",   // s0 = 0
            "mv x9,  x0",   // s1 = 0
            "mv x18, x0",   // s2 = 0
            "mv x19, x0",   // s3 = 0
            "mv x20, x0",   // s4 = 0
            "mv x21, x0",   // s5 = 0
            "mv x22, x0",   // s6 = 0
            "mv x23, x0",   // s7 = 0
            "mv x24, x0",   // s8 = 0
            "mv x25, x0",   // s9 = 0
            "mv x26, x0",   // s10 = 0
            "mv x27, x0",   // s11 = 0
            "mv x28, x0",   // t3 = 0
            "mv x29, x0",   // t4 = 0
            "mv x30, x0",   // t5 = 0
            "mv x31, x0",   // t6 = 0
            "jr x16",       // 跳转到入口
            in("x10") sp,
            in("x16") entry,
            options(noreturn)
        );
    }
}

// ---------------------------------------------------------------------------
// Panic / alloc error handlers
// ---------------------------------------------------------------------------

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop { unsafe { asm!("wfi"); } }
}
