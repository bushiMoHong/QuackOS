//! Linux wall-clock, CPU-time and interval-timer syscalls.

use crate::{errno, native};
use crate::task::TaskStruct;

const NS_PER_SEC: u64 = 1_000_000_000;
const US_PER_SEC: u64 = 1_000_000;
pub const CLOCK_TICKS_PER_SEC: u64 = 100;

fn clock_ns(clock: usize) -> Result<u64, isize> {
    match clock {
        // CLOCK_REALTIME currently shares the monotonic clock's origin.
        0 | 1 | 4..=7 => Ok(native::monotonic_time_ns()),
        2 | 3 => {
            let [user, system, _, _] = native::cpu_times()?;
            Ok(user.saturating_add(system))
        }
        _ => Err(errno::EINVAL),
    }
}

pub fn clock_gettime(clock: usize, output: usize) -> Result<(), isize> {
    native::write_user(output, timespec(clock_ns(clock)?))
}

pub fn gettimeofday(output: usize) -> Result<(), isize> {
    if output != 0 {
        native::write_user(output, timeval(native::monotonic_time_ns()))?;
    }
    Ok(())
}

/// times(buf) returns elapsed clock ticks and fills struct tms when requested.
pub fn times(output: usize) -> Result<u64, isize> {
    const NS_PER_TICK: u64 = NS_PER_SEC / CLOCK_TICKS_PER_SEC;
    if output != 0 {
        let fields = native::cpu_times()?.map(|ns| (ns / NS_PER_TICK) as i64);
        native::write_user(output, fields)?;
    }
    Ok(native::monotonic_time_ns() / NS_PER_TICK)
}

fn duration([seconds, fraction]: [i64; 2], fractions_per_sec: u64) -> Result<u64, isize> {
    if seconds < 0 || fraction < 0 || fraction as u64 >= fractions_per_sec {
        return Err(errno::EINVAL);
    }
    (seconds as u64).checked_mul(NS_PER_SEC)
        .and_then(|ns| ns.checked_add(fraction as u64 * (NS_PER_SEC / fractions_per_sec)))
        .ok_or(errno::EINVAL)
}

fn timespec(ns: u64) -> [i64; 2] {
    [(ns / NS_PER_SEC) as i64, (ns % NS_PER_SEC) as i64]
}

fn timeval(ns: u64) -> [i64; 2] {
    [(ns / NS_PER_SEC) as i64, (ns % NS_PER_SEC / 1000) as i64]
}

fn itimerval(which: usize, input: Option<(u64, u64)>, output: usize) -> Result<(), isize> {
    match which {
        0 => {},
        1 | 2 => return Err(errno::ENOSYS),
        _ => return Err(errno::EINVAL),
    }
    if output != 0 {
        native::check_memory(output, 32, true)?;
    }
    let mut old = [0u64; 2];
    let ptr = if output == 0 { 0 } else { old.as_mut_ptr() as usize };
    if let Some((value, interval)) = input {
        native::real_timer(1, value, interval, ptr)?;
    } else {
        native::real_timer(0, 0, 0, ptr)?;
    }
    if output != 0 {
        native::write_user(output, [timeval(old[1]), timeval(old[0])])?;
    }
    Ok(())
}

pub fn getitimer(which: usize, output: usize) -> Result<(), isize> {
    if output == 0 {
        return Err(errno::EFAULT);
    }
    itimerval(which, None, output)
}

pub fn setitimer(which: usize, request: usize, previous: usize) -> Result<(), isize> {
    let [interval, value] = if request == 0 { [[0; 2]; 2] } else { native::read_user(request)? };
    let value = duration(value, US_PER_SEC)?;
    let interval = duration(interval, US_PER_SEC)?;
    itimerval(which, Some((value, interval)), previous)
}

pub fn clock_getres(clock: usize, output: usize) -> Result<(), isize> {
    if clock > 7 {
        return Err(errno::EINVAL);
    }
    if output != 0 {
        native::write_user(output, [0i64, 1])?;
    }
    Ok(())
}

pub fn nanosleep(task: &TaskStruct, request: usize, remaining: usize) -> Result<(), isize> {
    clock_nanosleep(task, 1, 0, request, remaining)
}

pub fn clock_nanosleep(task: &TaskStruct, clock: usize, flags: usize, request: usize, remaining: usize) -> Result<(), isize> {
    if !matches!(clock, 0 | 1 | 7) || flags > 1 {
        return Err(errno::EINVAL);
    }
    let duration = duration(native::read_user(request)?, NS_PER_SEC)?;
    let end = if flags == 1 { duration } else {
        native::monotonic_time_ns().checked_add(duration).ok_or(errno::EINVAL)?
    };
    loop {
        let left = end.saturating_sub(native::monotonic_time_ns());
        if left == 0 {
            return Ok(());
        }
        if task.signals.has_deliverable() {
            if flags == 0 && remaining != 0 {
                native::write_user(remaining, timespec(left))?;
            }
            return Err(errno::EINTR);
        }
        unsafe { native::yield_cpu(); }
    }
}
