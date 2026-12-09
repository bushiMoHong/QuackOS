//! Linux signal dispositions, masks and user-stack signal frames.

use crate::{errno, native, LinuxContext};
use crate::task::TaskStruct;
use core::mem::{offset_of, size_of};

const SIGNAL_COUNT: usize = 64;
const SIGKILL: usize = 9;
const SIGSEGV: usize = 11;
const SIGALRM: usize = 14;
const SIGSTOP: usize = 19;
const SIG_IGN: u64 = 1;
const SA_SIGINFO: u64 = 0x0000_0004;
#[cfg(target_arch = "aarch64")]
const SA_RESTORER: u64 = 0x0400_0000;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;
const SS_ONSTACK: u32 = 1;
const SS_DISABLE: u32 = 2;

const fn bit(signo: usize) -> u64 {
    1 << (signo - 1)
}

fn blockable(mask: u64) -> u64 {
    mask & !(bit(SIGKILL) | bit(SIGSTOP))
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SigAction {
    handler: u64,
    flags: u64,
    #[cfg(target_arch = "aarch64")]
    restorer: u64,
    mask: u64,
}

impl SigAction {
    const DEFAULT: Self = Self {
        handler: 0, flags: 0,
        #[cfg(target_arch = "aarch64")]
        restorer: 0,
        mask: 0,
    };
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SigStack {
    addr: u64,
    flags: u32,
    pad: u32,
    len: u64,
}

impl SigStack {
    const DISABLED: Self = Self { addr: 0, flags: SS_DISABLE, pad: 0, len: 0 };

    fn contains(self, sp: u64) -> bool {
        self.flags & SS_DISABLE == 0 && sp > self.addr && sp - self.addr <= self.len
    }
}

pub struct SignalState {
    actions: [SigAction; SIGNAL_COUNT],
    mask: u64,
    pending: u64,
    suspend_mask: Option<u64>,
    alt_stack: SigStack,
}

impl SignalState {
    pub const fn new() -> Self {
        Self {
            actions: [SigAction::DEFAULT; SIGNAL_COUNT],
            mask: 0,
            pending: 0,
            suspend_mask: None,
            alt_stack: SigStack::DISABLED,
        }
    }

    pub fn save_exec(&self, info: &mut crate::bootinfo::BootInfo) {
        info.signal_mask = self.mask;
        info.pending_signals = self.pending;
        info.ignored_signals = self.actions.iter().enumerate().fold(0, |mask, (index, action)| {
            if action.handler == SIG_IGN { mask | bit(index + 1) } else { mask }
        });
    }

    pub fn restore_exec(&mut self, info: &crate::bootinfo::BootInfo) {
        self.mask = blockable(info.signal_mask);
        self.pending = info.pending_signals;
        for (index, action) in self.actions.iter_mut().enumerate() {
            if info.ignored_signals & bit(index + 1) != 0 {
                action.handler = SIG_IGN;
            }
        }
    }

    pub fn replace_mask(&mut self, mask: u64) -> u64 {
        core::mem::replace(&mut self.mask, blockable(mask))
    }

    pub fn finish_wait_mask(&mut self, mask: u64, interrupted: bool) {
        if interrupted {
            self.suspend_mask = Some(mask);
        } else {
            self.replace_mask(mask);
        }
    }

    pub fn take_pending(&mut self) -> u64 {
        core::mem::take(&mut self.pending)
    }

    pub fn restore_pending(&mut self, pending: u64) {
        self.pending |= pending;
    }

    fn pending_mask(&self) -> u64 {
        let alarm = if native::real_timer(2, 0, 0, 0).unwrap_or(false) { bit(SIGALRM) } else { 0 };
        self.pending | alarm
    }

    fn ready(&self) -> u64 {
        self.pending_mask() & !self.mask
    }

    fn ignored(&self, signo: usize) -> bool {
        let handler = self.actions[signo - 1].handler;
        handler == SIG_IGN || (handler == 0 && matches!(signo, 17 | 18 | 23 | 28))
    }

    fn consume(&mut self, signo: usize) -> bool {
        self.pending &= !bit(signo);
        signo == SIGALRM && native::real_timer(3, 0, 0, 0).unwrap_or(false)
    }

    /// Used by interruptible syscall loops before resuming Linux.
    pub fn has_deliverable(&self) -> bool {
        let mut ready = self.ready();
        while ready != 0 {
            let signo = ready.trailing_zeros() as usize + 1;
            if !self.ignored(signo) {
                return true;
            }
            ready &= !bit(signo);
        }
        false
    }

    fn next_signal(&mut self) -> Option<usize> {
        let mut ready = self.ready();
        while ready != 0 {
            let signo = ready.trailing_zeros() as usize + 1;
            ready &= !bit(signo);
            if !self.ignored(signo) {
                return Some(signo);
            }
            self.consume(signo);
        }
        None
    }
}

pub fn sigaction(task: &mut TaskStruct, signo: usize, act: usize, old: usize, size: usize) -> Result<(), isize> {
    if size != 8 || !(1..=SIGNAL_COUNT).contains(&signo)
        || (act != 0 && matches!(signo, SIGKILL | SIGSTOP))
    {
        return Err(errno::EINVAL);
    }
    let next: Option<SigAction> = (act != 0).then(|| native::read_user(act)).transpose()?;
    let current = task.signals.actions[signo - 1];
    if old != 0 {
        native::write_user(old, current)?;
    }
    if let Some(mut action) = next {
        action.mask = blockable(action.mask);
        task.signals.actions[signo - 1] = action;
        if task.signals.ignored(signo) {
            task.signals.consume(signo);
        }
    }
    Ok(())
}

pub fn sigprocmask(task: &mut TaskStruct, how: usize, set: usize, old: usize, size: usize) -> Result<(), isize> {
    if size != 8 || (set != 0 && how > 2) {
        return Err(errno::EINVAL);
    }
    let next: Option<u64> = (set != 0).then(|| native::read_user(set)).transpose()?;
    let mask = task.signals.mask;
    if old != 0 {
        native::write_user(old, mask)?;
    }
    if let Some(bits) = next {
        task.signals.mask = blockable(match how {
            0 => mask | bits,
            1 => mask & !bits,
            _ => bits,
        });
    }
    Ok(())
}

pub fn sigpending(task: &TaskStruct, set: usize, size: usize) -> Result<(), isize> {
    if size != 8 {
        return Err(errno::EINVAL);
    }
    native::write_user(set, task.signals.pending_mask() & task.signals.mask)
}

pub fn sigsuspend(task: &mut TaskStruct, set: usize, size: usize) -> Result<(), isize> {
    if size != 8 {
        return Err(errno::EINVAL);
    }
    let mask = native::read_user(set)?;
    task.signals.suspend_mask = Some(task.signals.mask);
    task.signals.mask = blockable(mask);
    while !task.signals.has_deliverable() {
        unsafe { native::yield_cpu(); }
    }
    Err(errno::EINTR)
}

pub fn sigaltstack(task: &mut TaskStruct, stack: usize, old: usize, sp: u64) -> Result<(), isize> {
    let prev = task.signals.alt_stack;
    let on_stack = prev.contains(sp);
    let next: Option<SigStack> = (stack != 0).then(|| native::read_user(stack)).transpose()?;
    if let Some(stack) = next {
        if on_stack {
            return Err(errno::EPERM);
        }
        match stack.flags {
            SS_DISABLE => {},
            0 => {
                if stack.len < MIN_SIG_STACK || stack.addr.checked_add(stack.len).is_none() {
                    return Err(errno::ENOMEM);
                }
            }
            _ => return Err(errno::EINVAL),
        }
    }
    if old != 0 {
        native::write_user(old, SigStack { flags: if on_stack { SS_ONSTACK } else { prev.flags }, ..prev })?;
    }
    if let Some(stack) = next {
        task.signals.alt_stack = if stack.flags == SS_DISABLE { SigStack::DISABLED } else { stack };
    }
    Ok(())
}

pub fn signal_self(task: &mut TaskStruct, pid: usize, tid: usize, signo: usize) -> Result<(), isize> {
    if signo > SIGNAL_COUNT {
        return Err(errno::EINVAL);
    }
    if pid != task.pid as usize || tid != task.pid as usize || signo == SIGSTOP || signo > 31 {
        return Err(errno::ENOSYS);
    }
    if signo != 0 && !task.signals.ignored(signo) {
        task.signals.pending |= bit(signo);
    }
    Ok(())
}

#[cfg(target_arch = "riscv64")]
const MIN_SIG_STACK: u64 = 4096;
#[cfg(target_arch = "aarch64")]
const MIN_SIG_STACK: u64 = 5120;

#[cfg(target_arch = "riscv64")]
const EXT_STATE_SIZE: usize = 2344;
#[cfg(target_arch = "aarch64")]
const EXT_STATE_SIZE: usize = 0;

#[repr(C, align(16))]
struct SignalFrame {
    info: [u8; 128],
    // Linux ucontext_t starts here.
    flags: u64,
    link: u64,
    stack: SigStack,
    mask: u64,
    unused_mask: [u8; 120],
    machine: MachineContext,
    // Private trailer for the interrupted RV64 vector registers and status.
    ext: [u8; EXT_STATE_SIZE],
    status: u64,
}

#[cfg(target_arch = "riscv64")]
#[repr(C, align(16))]
struct MachineContext {
    regs: [u64; 32], // pc followed by architectural x1 through x31
    fp: [u8; 528],
}

#[cfg(target_arch = "aarch64")]
#[repr(C, align(16))]
struct MachineContext {
    fault_address: u64,
    regs: [u64; 31],
    sp: u64,
    pc: u64,
    pstate: u64,
    pad: u64,
    fp: [u8; 4096],
}

const _: () = assert!(offset_of!(SignalFrame, machine) == 304);
const _: () = assert!(size_of::<SignalFrame>() <= MIN_SIG_STACK as usize);

#[cfg(target_arch = "riscv64")]
const ABI_REGS: [usize; 32] = [
    31, 9, 33, 11, 12, 13, 14, 15, 16, 17, 0, 1, 2, 3, 4, 5,
    6, 7, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 10,
];

impl MachineContext {
    fn save(&mut self, saved: &LinuxContext) {
        #[cfg(target_arch = "riscv64")]
        for (reg, index) in self.regs.iter_mut().zip(ABI_REGS) {
            *reg = saved.regs[index];
        }
        #[cfg(target_arch = "aarch64")]
        {
            self.regs.copy_from_slice(&saved.regs[..31]);
            self.pc = saved.regs[31];
            self.pstate = saved.regs[32];
            self.sp = saved.regs[33];
        }
    }

    fn restore(&self, saved: &mut LinuxContext, _status: u64) {
        #[cfg(target_arch = "riscv64")]
        {
            for (reg, index) in self.regs.iter().zip(ABI_REGS) {
                saved.regs[index] = *reg;
            }
            saved.regs[8] = saved.regs[7];
            saved.regs[32] = _status;
        }
        #[cfg(target_arch = "aarch64")]
        {
            saved.regs[..31].copy_from_slice(&self.regs);
            saved.regs[31] = self.pc;
            saved.regs[32] = self.pstate;
            saved.regs[33] = self.sp;
        }
    }
}

#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    ".pushsection .text",
    ".global linux_signal_restorer",
    ".balign 4",
    "linux_signal_restorer:",
    "li a7, 139",
    "ecall",
    "unimp",
    ".popsection",
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".pushsection .text",
    ".global linux_signal_restorer",
    ".balign 4",
    "linux_signal_restorer:",
    "mov x8, #139",
    "svc #0",
    "brk #0",
    ".popsection",
);

extern "C" {
    fn linux_signal_restorer();
}

pub fn deliver(task: &mut TaskStruct, saved: &mut LinuxContext, ret: usize, restartable: bool) -> Option<SignalEntry> {
    let signals = &mut task.signals;
    let signo = signals.next_signal()?;
    let action = signals.actions[signo - 1];
    let from_timer = signals.consume(signo);
    if action.handler == 0 {
        native::exit_signal(signo);
    }

    let sp = saved.regs[33];
    let alt = signals.alt_stack;
    let use_alt = action.flags & SA_ONSTACK != 0 && alt.flags != SS_DISABLE && !alt.contains(sp);
    let top = if use_alt { alt.addr.saturating_add(alt.len) } else { sp };
    let Some(frame_sp) = top.checked_sub(size_of::<SignalFrame>() as u64).map(|sp| sp & !15) else {
        native::exit_signal(SIGSEGV);
    };
    let frame_addr = frame_sp as usize;
    if ((use_alt || alt.contains(sp)) && frame_sp < alt.addr)
        || native::check_memory(frame_addr, size_of::<SignalFrame>(), true).is_err()
    {
        native::exit_signal(SIGSEGV);
    }

    let frame = unsafe {
        let ptr = frame_addr as *mut SignalFrame;
        ptr.write_bytes(0, 1);
        &mut *ptr
    };
    frame.info[..4].copy_from_slice(&(signo as i32).to_ne_bytes());
    if from_timer {
        frame.info[8..12].copy_from_slice(&128i32.to_ne_bytes()); // SI_KERNEL
    } else {
        frame.info[16..20].copy_from_slice(&(task.pid as i32).to_ne_bytes());
        frame.info[20..24].copy_from_slice(&(task.uid as u32).to_ne_bytes());
    }
    frame.stack = SigStack { flags: if alt.contains(sp) { SS_ONSTACK } else { alt.flags }, ..alt };
    frame.mask = signals.suspend_mask.take().unwrap_or(signals.mask);
    if restartable && action.flags & SA_RESTART != 0 {
        // Leave the original first argument in place when reissuing the syscall.
        saved.regs[31] -= 4;
    } else {
        saved.regs[0] = ret as u64;
    }
    frame.machine.save(saved);
    frame.status = saved.regs[32];

    signals.mask |= action.mask;
    if action.flags & SA_NODEFER == 0 {
        signals.mask |= bit(signo);
    }
    signals.mask = blockable(signals.mask);
    if action.flags & SA_RESETHAND != 0 {
        signals.actions[signo - 1] = SigAction::DEFAULT;
    }

    saved.regs[31] = action.handler;
    saved.regs[33] = frame_sp;
    let restorer = linux_signal_restorer as *const () as u64;
    #[cfg(target_arch = "riscv64")]
    { saved.regs[9] = restorer; }
    #[cfg(target_arch = "aarch64")]
    {
        saved.regs[30] = if action.flags & SA_RESTORER != 0 && action.restorer != 0 {
            action.restorer
        } else {
            restorer
        };
    }
    if action.flags & SA_SIGINFO != 0 {
        saved.regs[1] = frame_sp;
        saved.regs[2] = frame_sp + offset_of!(SignalFrame, flags) as u64;
    }
    Some(SignalEntry {
        signo,
        extensions: frame.ext.as_ptr() as usize,
        fp: frame.machine.fp.as_ptr() as usize,
    })
}

pub struct SignalEntry {
    pub signo: usize,
    pub extensions: usize,
    pub fp: usize,
}

pub fn sigreturn(task: &mut TaskStruct, saved: &mut LinuxContext) -> usize {
    let sp = saved.regs[33] as usize;
    if sp % 16 != 0 || native::check_memory(sp, size_of::<SignalFrame>(), false).is_err() {
        native::exit_signal(SIGSEGV);
    }
    let frame = unsafe { &*(sp as *const SignalFrame) };
    if native::restore_signal_state(frame.ext.as_ptr() as usize, frame.machine.fp.as_ptr() as usize).is_err() {
        native::exit_signal(SIGSEGV);
    }
    task.signals.mask = blockable(frame.mask);
    task.signals.alt_stack = SigStack { flags: frame.stack.flags & SS_DISABLE, ..frame.stack };
    frame.machine.restore(saved, frame.status);
    saved.regs[0] as usize
}
