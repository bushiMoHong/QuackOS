//! Dispatch traps from `trap.S` to the installed kernel callbacks.
//!
//! Each callback is stored as a thin function pointer. The assembly restores
//! the trap frame and executes `sret` when the handler returns.

use super::context::{ExceptionKind, ExceptionSource, TrapFrame};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// ---------------------------------------------------------------------------
// Six handler function pointers — one per exception category
// ---------------------------------------------------------------------------

type TrapFn = unsafe fn(tf: &mut TrapFrame);

// 函数指针存进 AtomicUsize（不可变 static + 原子访问），避免 `static mut`
// 在 rlib 多 codegen-unit 下被复制导致「写入的副本」和「读取的副本」不一致。
static HANDLE_USER_SYNC: AtomicUsize = AtomicUsize::new(0);
static HANDLE_USER_IRQ: AtomicUsize = AtomicUsize::new(0);
static HANDLE_KERNEL_SYNC: AtomicUsize = AtomicUsize::new(0);
static HANDLE_KERNEL_IRQ: AtomicUsize = AtomicUsize::new(0);
static HANDLE_FIQ: AtomicUsize = AtomicUsize::new(0);
static HANDLE_SERROR: AtomicUsize = AtomicUsize::new(0);

#[inline]
unsafe fn call_handler(slot: &AtomicUsize, name: &str, tf: &mut TrapFrame) {
    let f = slot.load(Ordering::Relaxed);
    if f == 0 {
        panic!("{} handler not installed", name);
    }
    let f: TrapFn = core::mem::transmute(f);
    f(tf);
}

/// Set once `set_trap_handler` has been called.
static HANDLER_INSTALLED: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Install / register
// ---------------------------------------------------------------------------

/// Install the per-category trap handler functions.
///
/// Each `TrapFn` is a thin `unsafe fn(&mut TrapFrame)` — no data pointer,
/// no vtable.  If the handler needs state, use a `static` or `#[no_mangle]`
/// global in the binary crate and reference it from within the function.
///
/// # Safety
///
/// Call once during boot, before enabling IRQs or entering userspace.
pub fn set_trap_fns(
    user_sync: TrapFn,
    user_irq: TrapFn,
    kernel_sync: TrapFn,
    kernel_irq: TrapFn,
    fiq: TrapFn,
    serror: TrapFn,
) {
    HANDLE_USER_SYNC.store(user_sync as usize, Ordering::Relaxed);
    HANDLE_USER_IRQ.store(user_irq as usize, Ordering::Relaxed);
    HANDLE_KERNEL_SYNC.store(kernel_sync as usize, Ordering::Relaxed);
    HANDLE_KERNEL_IRQ.store(kernel_irq as usize, Ordering::Relaxed);
    HANDLE_FIQ.store(fiq as usize, Ordering::Relaxed);
    HANDLE_SERROR.store(serror as usize, Ordering::Relaxed);
    HANDLER_INSTALLED.store(true, Ordering::Release);
}

/// Return `true` if a trap handler has been installed.
pub fn is_handler_installed() -> bool {
    HANDLER_INSTALLED.load(Ordering::Acquire)
}

// ---------------------------------------------------------------------------
// Trait interface (for convenience in the binary crate)
// ---------------------------------------------------------------------------

/// Trait for implementing a complete set of trap handlers.
///
/// Implement this, then call `install_trap_handler::<T>()` to register
/// the trait methods as individual function pointers.
pub trait TrapHandler {
    fn handle_user_sync(tf: &mut TrapFrame);
    fn handle_user_irq(tf: &mut TrapFrame);
    fn handle_kernel_sync(tf: &mut TrapFrame);
    fn handle_kernel_irq(tf: &mut TrapFrame);
    fn handle_fiq(tf: &mut TrapFrame);
    fn handle_serror(tf: &mut TrapFrame);
}

/// Register a `TrapHandler` implementation as the global trap handler.
///
/// Example:
/// ```ignore
/// struct MyHandler;
/// impl TrapHandler for MyHandler { ... }
/// install_trap_handler::<MyHandler>();
/// ```
pub fn install_trap_handler<H: TrapHandler>() {
    set_trap_fns(
        H::handle_user_sync,
        H::handle_user_irq,
        H::handle_kernel_sync,
        H::handle_kernel_irq,
        H::handle_fiq,
        H::handle_serror,
    );
}

// ---------------------------------------------------------------------------
// C entry point — called from trap.S
// ---------------------------------------------------------------------------

/// The assembly-level trap entry dispatches here.
#[no_mangle]
pub unsafe extern "C" fn trap_handler(tf: &mut TrapFrame) {
    let source = tf.source();
    let kind = tf.kind();

    match (source, kind) {
        // ---------- userspace ----------
        (ExceptionSource::LowerAArch64, ExceptionKind::Synchronous) => {
            call_handler(&HANDLE_USER_SYNC, "user sync", tf);
        }
        (ExceptionSource::LowerAArch64, ExceptionKind::Irq) => {
            call_handler(&HANDLE_USER_IRQ, "user IRQ", tf);
        }
        (ExceptionSource::LowerAArch64, ExceptionKind::Fiq) => {
            call_handler(&HANDLE_FIQ, "FIQ", tf);
        }
        (ExceptionSource::LowerAArch64, ExceptionKind::SError) => {
            call_handler(&HANDLE_SERROR, "SError", tf);
        }

        // ---------- kernel ----------
        (ExceptionSource::CurrentSpEl0 | ExceptionSource::CurrentSpElx, ExceptionKind::Synchronous) => {
            call_handler(&HANDLE_KERNEL_SYNC, "kernel sync", tf);
        }
        (ExceptionSource::CurrentSpEl0 | ExceptionSource::CurrentSpElx, ExceptionKind::Irq) => {
            call_handler(&HANDLE_KERNEL_IRQ, "kernel IRQ", tf);
        }
        (ExceptionSource::CurrentSpEl0 | ExceptionSource::CurrentSpElx, ExceptionKind::Fiq) => {
            call_handler(&HANDLE_FIQ, "FIQ", tf);
        }
        (ExceptionSource::CurrentSpEl0 | ExceptionSource::CurrentSpElx, ExceptionKind::SError) => {
            call_handler(&HANDLE_SERROR, "SError", tf);
        }

        // ---------- AArch32 (unexpected) ----------
        (ExceptionSource::LowerAArch32, _) => {
            panic!("unexpected AArch32 exception: {:?} {:?}", source, kind);
        }
    }
}

// ---------------------------------------------------------------------------
// Default handler
// ---------------------------------------------------------------------------

/// Register a handler that panics on every unhandled trap.
pub fn install_default_handler() {
    set_trap_fns(
        default_user_sync,
        default_unhandled_irq,
        default_kernel_sync,
        default_unhandled_irq,
        default_unhandled_irq,
        default_unhandled_irq,
    );
}

unsafe fn default_user_sync(tf: &mut TrapFrame) {
    panic!("unhandled user sync: elr={:#018x}", tf.elr);
}

unsafe fn default_kernel_sync(tf: &mut TrapFrame) {
    panic!("unhandled kernel sync: elr={:#018x}", tf.elr);
}

unsafe fn default_unhandled_irq(tf: &mut TrapFrame) {
    panic!("unhandled exception at elr={:#018x}", tf.elr);
}
