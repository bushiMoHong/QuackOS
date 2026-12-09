//! RISC-V supervisor status and trap cause bits.

pub const SSTATUS_SPP: usize = 1 << 8;
pub const INTERRUPT: usize = 1 << (usize::BITS - 1);

pub const INSTRUCTION_MISALIGNED: usize = 0;
pub const ILLEGAL_INSTRUCTION: usize = 2;
pub const BREAKPOINT: usize = 3;
pub const LOAD_MISALIGNED: usize = 4;
pub const STORE_MISALIGNED: usize = 6;
pub const USER_ECALL: usize = 8;
pub const INSTRUCTION_PAGE_FAULT: usize = 12;
pub const LOAD_PAGE_FAULT: usize = 13;
pub const STORE_PAGE_FAULT: usize = 15;

pub const SUPERVISOR_TIMER_IRQ: usize = INTERRUPT | 5;
pub const SUPERVISOR_EXTERNAL_IRQ: usize = INTERRUPT | 9;
