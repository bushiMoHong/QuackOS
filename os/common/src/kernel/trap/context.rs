//! Adapt native trap frames to the register convention used by common syscall handlers.

#[cfg(target_arch = "aarch64")]
pub use crate::arch::base::trap::{GeneralRegs, TrapFrame, UserContext};
#[cfg(target_arch = "riscv64")]
pub use riscv64::{GeneralRegs, NativeFrame as UserContext, TrapFrame};

/// SIMD/FP state saved below an AArch64 user trap frame by vector.S.
#[cfg(target_arch = "aarch64")]
#[derive(Debug, Clone, Copy)]
#[repr(C, align(16))]
pub struct FpsimdContext {
    pub magic: u32,
    pub size: u32,
    fpsr: u32,
    fpcr: u32,
    regs: [u128; 32],
}

#[cfg(target_arch = "aarch64")]
impl FpsimdContext {
    pub const MAGIC: u32 = 0x4650_8001;
    pub const EMPTY: Self = Self { magic: 0, size: 0, fpsr: 0, fpcr: 0, regs: [0; 32] };

    pub fn size() -> usize {
        core::mem::size_of::<Self>()
    }

    /// Only valid for a live user-origin trap from the exception vector.
    pub unsafe fn from_trap(frame: &TrapFrame) -> *mut Self {
        (frame as *const TrapFrame as usize - Self::size()) as *mut Self
    }
}

#[cfg(target_arch = "aarch64")]
const _: () = assert!(core::mem::size_of::<FpsimdContext>() == 528);

/// Address of the architecture-specific initial context below the scheduler context.
pub fn user_context_address(task_context: usize) -> usize {
    task_context - core::mem::size_of::<UserContext>().next_multiple_of(16)
}

pub fn new_user_context(entry: usize, sp: usize, arg: usize) -> UserContext {
    into_user_context(TrapFrame {
        elr: entry,
        sp,
        general: GeneralRegs { x0: arg, ..Default::default() },
        ..Default::default()
    })
}

#[cfg(target_arch = "aarch64")]
pub fn into_user_context(frame: TrapFrame) -> UserContext {
    UserContext {
        trap_num: frame.trap_num,
        elr: frame.elr,
        spsr: frame.spsr,
        sp: frame.sp,
        tpidr: frame.tpidr,
        general: frame.general,
    }
}

#[cfg(target_arch = "riscv64")]
pub fn into_user_context(frame: TrapFrame) -> UserContext {
    let mut native = UserContext::default();
    frame.write_back(&mut native);
    native
}

#[cfg(target_arch = "riscv64")]
mod riscv64 {
    pub use crate::arch::base::trap::TrapFrame as NativeFrame;

    /// Register slots used by the common syscall handlers and reflected LinuxContext ABI.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct GeneralRegs {
        pub x0: usize,
        pub x1: usize,
        pub x2: usize,
        pub x3: usize,
        pub x4: usize,
        pub x5: usize,
        pub x6: usize,
        pub x7: usize,
        pub x8: usize,
        pub x9: usize,
        pub x10: usize,
        pub x11: usize,
        pub x12: usize,
        pub x13: usize,
        pub x14: usize,
        pub x15: usize,
        pub x16: usize,
        pub x17: usize,
        pub x18: usize,
        pub x19: usize,
        pub x20: usize,
        pub x21: usize,
        pub x22: usize,
        pub x23: usize,
        pub x24: usize,
        pub x25: usize,
        pub x26: usize,
        pub x27: usize,
        pub x28: usize,
        pub x29: usize,
        pub x30: usize,
    }

    #[derive(Debug, Default)]
    pub struct TrapFrame {
        pub elr: usize,
        pub spsr: usize,
        pub sp: usize,
        pub tpidr: usize,
        pub general: GeneralRegs,
        pub cause: usize,
        pub badaddr: usize,
    }

    impl TrapFrame {
        pub fn from_native(frame: &NativeFrame) -> Self {
            Self {
                elr: frame.epc,
                spsr: frame.status,
                sp: frame.sp,
                tpidr: frame.tp,
                cause: frame.cause,
                badaddr: frame.badaddr,
                general: GeneralRegs {
                    x0: frame.a0,
                    x1: frame.a1,
                    x2: frame.a2,
                    x3: frame.a3,
                    x4: frame.a4,
                    x5: frame.a5,
                    x6: frame.a6,
                    x7: frame.a7,
                    x8: frame.a7,
                    x9: frame.ra,
                    x10: frame.t6,
                    x11: frame.gp,
                    x12: frame.tp,
                    x13: frame.t0,
                    x14: frame.t1,
                    x15: frame.t2,
                    x16: frame.s0,
                    x17: frame.s1,
                    x18: frame.s2,
                    x19: frame.s3,
                    x20: frame.s4,
                    x21: frame.s5,
                    x22: frame.s6,
                    x23: frame.s7,
                    x24: frame.s8,
                    x25: frame.s9,
                    x26: frame.s10,
                    x27: frame.s11,
                    x28: frame.t3,
                    x29: frame.t4,
                    x30: frame.t5,
                },
            }
        }

        pub fn write_back(&self, frame: &mut NativeFrame) {
            frame.epc = self.elr;
            frame.status = self.spsr;
            frame.sp = self.sp;
            frame.tp = self.tpidr;
            let regs = &self.general;
            // x8 mirrors a7 for dispatch, and x12 preserves tp in LinuxContext.
            frame.a0 = regs.x0;
            frame.a1 = regs.x1;
            frame.a2 = regs.x2;
            frame.a3 = regs.x3;
            frame.a4 = regs.x4;
            frame.a5 = regs.x5;
            frame.a6 = regs.x6;
            frame.a7 = regs.x7;
            frame.ra = regs.x9;
            frame.t6 = regs.x10;
            frame.gp = regs.x11;
            frame.t0 = regs.x13;
            frame.t1 = regs.x14;
            frame.t2 = regs.x15;
            frame.s0 = regs.x16;
            frame.s1 = regs.x17;
            frame.s2 = regs.x18;
            frame.s3 = regs.x19;
            frame.s4 = regs.x20;
            frame.s5 = regs.x21;
            frame.s6 = regs.x22;
            frame.s7 = regs.x23;
            frame.s8 = regs.x24;
            frame.s9 = regs.x25;
            frame.s10 = regs.x26;
            frame.s11 = regs.x27;
            frame.t3 = regs.x28;
            frame.t4 = regs.x29;
            frame.t5 = regs.x30;
        }

        pub fn fault_addr(&self) -> usize {
            self.badaddr
        }
    }
}
