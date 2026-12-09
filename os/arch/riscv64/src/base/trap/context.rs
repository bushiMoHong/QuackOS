//! Native RV64 register frame shared with the trap entry assembly.

use super::consts::{INTERRUPT, SSTATUS_SPP};

/// Saved RV64 integer registers in Linux pt_regs order, followed by the trap CSRs.
#[derive(Debug, Default, Clone, Copy, Eq, PartialEq)]
#[repr(C, align(16))]
pub struct TrapFrame {
    pub epc: usize,
    pub ra: usize,
    pub sp: usize,
    pub gp: usize,
    pub tp: usize,
    pub t0: usize,
    pub t1: usize,
    pub t2: usize,
    pub s0: usize,
    pub s1: usize,
    pub a0: usize,
    pub a1: usize,
    pub a2: usize,
    pub a3: usize,
    pub a4: usize,
    pub a5: usize,
    pub a6: usize,
    pub a7: usize,
    pub s2: usize,
    pub s3: usize,
    pub s4: usize,
    pub s5: usize,
    pub s6: usize,
    pub s7: usize,
    pub s8: usize,
    pub s9: usize,
    pub s10: usize,
    pub s11: usize,
    pub t3: usize,
    pub t4: usize,
    pub t5: usize,
    pub t6: usize,
    pub status: usize,
    pub badaddr: usize,
    pub cause: usize,
}

impl TrapFrame {
    pub fn is_user(&self) -> bool {
        self.status & SSTATUS_SPP == 0
    }

    pub fn is_interrupt(&self) -> bool {
        self.cause & INTERRUPT != 0
    }

    /// Enter user mode. The context must live on the current kernel stack.
    pub fn run(&mut self) -> ! {
        extern "C" {
            fn run_user(ctx: &TrapFrame) -> !;
        }
        self.status = if self.status == 0 {
            super::extensions::initial_user_status()
        } else {
            super::extensions::restored_user_status(self.status)
        };
        unsafe { run_user(self) }
    }
}

const _: () = assert!(core::mem::size_of::<TrapFrame>() == 288);
