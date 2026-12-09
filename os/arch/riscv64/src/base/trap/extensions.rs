//! Floating-point and vector state for RV64 user threads.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicUsize, Ordering};

const FS: usize = 1 << 13;
const VS: usize = 1 << 9;
const SPIE: usize = 1 << 5;
const MAX_VLEN_BYTES: usize = 64;
static STATUS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug)]
#[repr(C)]
pub struct UserExtensions {
    fp: [u64; 32],
    fcsr: usize,
    vl: usize,
    vtype: usize,
    vstart: usize,
    vcsr: usize,
    vectors: [u64; 32 * MAX_VLEN_BYTES / 8],
}

#[derive(Default)]
#[repr(C)]
pub struct SignalFpState {
    regs: [u64; 32],
    fcsr: u32,
    reserved: u32,
}

// liblinux reserves this many bytes after the Linux ABI signal frame.
const _: () = assert!(core::mem::size_of::<UserExtensions>() == 2344);

impl UserExtensions {
    pub const ZERO: Self = Self {
        fp: [0; 32],
        fcsr: 0,
        vl: 0,
        vtype: 0,
        vstart: 0,
        vcsr: 0,
        vectors: [0; 32 * MAX_VLEN_BYTES / 8],
    };

    // The kernel and the reflected liblinux handler run with FS and VS off.
    // The register file therefore still belongs to the interrupted thread.
    pub unsafe fn save(&mut self) {
        rv_save_extensions(self, STATUS.load(Ordering::Relaxed));
    }

    pub unsafe fn restore(&self) {
        rv_restore_extensions(self, STATUS.load(Ordering::Relaxed));
    }

    pub fn signal_fp(&self) -> SignalFpState {
        SignalFpState { regs: self.fp, fcsr: self.fcsr as u32, reserved: 0 }
    }

    pub fn set_signal_fp(&mut self, state: SignalFpState) {
        self.fp = state.regs;
        self.fcsr = (state.fcsr & 0xff) as usize;
    }
}

extern "C" {
    fn rv_save_extensions(state: *mut UserExtensions, enabled: usize);
    fn rv_restore_extensions(state: *const UserExtensions, enabled: usize);
}

global_asm!(
    include_str!("extensions.S"),
    fcsr = const core::mem::offset_of!(UserExtensions, fcsr),
    vl = const core::mem::offset_of!(UserExtensions, vl),
    vtype = const core::mem::offset_of!(UserExtensions, vtype),
    vstart = const core::mem::offset_of!(UserExtensions, vstart),
    vcsr = const core::mem::offset_of!(UserExtensions, vcsr),
    vectors = const core::mem::offset_of!(UserExtensions, vectors),
);

pub(super) unsafe fn init() {
    let previous: usize;
    let enabled: usize;
    asm!(
        "csrrs {previous}, sstatus, {mask}",
        "csrr {enabled}, sstatus",
        mask = in(reg) FS | VS,
        previous = out(reg) previous,
        enabled = out(reg) enabled,
    );
    let mut supported = enabled & FS;
    if enabled & VS != 0 {
        let vlenb: usize;
        asm!("csrr {}, 0xc22", out(reg) vlenb);
        if vlenb <= MAX_VLEN_BYTES {
            supported |= VS;
        }
    }
    asm!("csrw sstatus, {}", in(reg) (previous & !(FS | VS)));
    STATUS.store(supported, Ordering::Relaxed);
}

pub fn initial_user_status() -> usize {
    STATUS.load(Ordering::Relaxed) | SPIE
}

pub fn reflected_user_status() -> usize {
    SPIE
}

pub fn restored_user_status(saved: usize) -> usize {
    // Only the enabled extension fields may come from the user save area.
    let extensions = STATUS.load(Ordering::Relaxed);
    (saved & (extensions | (extensions << 1))) | SPIE
}
