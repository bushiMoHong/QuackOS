//! Software timer queue for IPC timeouts.
//!
//! Manages a sorted list of deadlines.  When a thread sets an IPC timeout,
//! its deadline is inserted into the queue.  If it's the earliest deadline,
//! the hardware timer is reprogrammed.  When the timer IRQ fires,
//! `check_timeouts()` wakes all expired threads with `IpcState::TimedOut`.

use alloc::vec::Vec;
use crate::kernel::sche::ThreadId;
use crate::arch::base::timer;
use spin::Mutex;

// ---------------------------------------------------------------------------
// Timer entry and queue
// ---------------------------------------------------------------------------

struct TimerDeadline {
    deadline_ticks: u64,
    tid: ThreadId,
}

/// Sorted by `deadline_ticks` ascending — index 0 is the earliest.
static TIMER_QUEUE: Mutex<Vec<TimerDeadline>> = Mutex::new(Vec::new());

/// A thread's wall-clock interval timer, in monotonic nanoseconds.
#[derive(Debug, Default)]
pub struct RealTimer {
    pub deadline: u64,
    pub interval: u64,
    pub pending: bool,
}

impl RealTimer {
    /// Standard signals coalesce. Periodic deadlines stay anchored to their
    /// original cadence even when user space handles them late.
    pub fn expire(&mut self, now: u64) -> bool {
        if self.deadline == 0 || now < self.deadline {
            return false;
        }
        self.pending = true;
        self.deadline = if self.interval == 0 {
            0
        } else {
            let until_next = self.interval - (now - self.deadline) % self.interval;
            now.saturating_add(until_next)
        };
        true
    }
}

/// Reprogram the shared hardware comparator for IPC and user deadlines.
pub fn rearm() {
    let next_ipc = TIMER_QUEUE.lock().first().map(|entry| entry.deadline_ticks);
    let next_user = crate::kernel::sche::with_all_threads(|threads| {
        threads.iter()
            .filter(|t| t.atomic_state() != crate::kernel::sche::ThreadState::Dying)
            .map(|t| t.linux_real_timer.deadline)
            .filter(|deadline| *deadline != 0)
            .min()
    });
    let freq = timer::get_cntfrq() as u64;
    let now = timer::get_time() as u64;
    let next_user = next_user.map(|deadline| {
        let ticks = (u128::from(deadline) * u128::from(freq)).div_ceil(1_000_000_000);
        let ticks = ticks.min(u128::from(u64::MAX)) as u64;
        // A different runnable thread may own the expired timer. Give it a
        // chance to run without continuously taking interrupts at this tick.
        if ticks <= now { now.saturating_add(freq / 1000) } else { ticks }
    });
    match next_ipc.into_iter().chain(next_user).min() {
        Some(next) => {
            timer::set_timer_cval(next as usize);
            timer::enable_timer();
        }
        None => timer::disable_timer(),
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Set an IPC timeout for a thread.
///
/// `timeout_ms == 0` is a no-op (infinite wait).
/// Otherwise computes `deadline = CNTPCT + ms_to_ticks(timeout_ms)`, inserts
/// into the sorted queue, and reprograms the hardware timer if this is now
/// the earliest deadline.
pub fn set_ipc_timeout(tid: ThreadId, timeout_ms: u32) {
    if timeout_ms == 0 {
        return;
    }

    let freq = timer::get_cntfrq() as u64;
    let now = timer::get_time() as u64;
    let ticks = (timeout_ms as u64) * freq / 1000;
    let deadline = now + ticks;

    // Store deadline in TCB
    let _ = crate::kernel::sche::with_thread_mut(tid, |t| {
        t.ipc_deadline = deadline;
    });

    {
        let mut queue = TIMER_QUEUE.lock();
        let pos = queue.partition_point(|entry| entry.deadline_ticks <= deadline);
        queue.insert(pos, TimerDeadline { deadline_ticks: deadline, tid });
    }
    rearm();
}

/// Cancel a thread's IPC timeout.
///
/// Removes the thread from the timer queue.  If the thread was the earliest
/// deadline, reprogram the hardware timer for the new earliest.
pub fn cancel_ipc_timeout(tid: ThreadId) {
    let deadline = crate::kernel::sche::with_thread_mut(tid, |t| {
        core::mem::take(&mut t.ipc_deadline)
    }).unwrap_or(0);
    if deadline != 0 {
        TIMER_QUEUE.lock().retain(|entry| entry.tid != tid);
        rearm();
    }
}

/// Scan for expired deadlines and wake the corresponding threads.
///
/// Called from the user-mode timer interrupt before rearming the comparator.
pub fn check_timeouts() {
    use crate::kernel::ipc::synchronization::IpcState;
    use crate::kernel::sche::thread;

    let now = timer::get_time() as u64;
    let mut expired = Vec::new();

    {
        let mut queue = TIMER_QUEUE.lock();
        while !queue.is_empty() && queue[0].deadline_ticks <= now {
            let entry = queue.remove(0);
            expired.push(entry.tid);
        }
    }

    for tid in &expired {
        // Clear deadline in TCB
        let _ = thread::with_thread_mut(*tid, |t| {
            t.ipc_deadline = 0;
        });
        // Wake the thread (sets ipc_state = Ready) and then override to
        // TimedOut.  Safe because the woken thread cannot run until we
        // return from the IRQ handler (single-core, no preemption).
        crate::kernel::sche::wake(*tid);
        let _ = thread::with_thread_mut(*tid, |t| {
            t.ipc_state = IpcState::TimedOut;
        });
    }
}

/// Initialise the timer subsystem.
pub fn init() {
    // Queue is const-initialised; nothing to do.
}
