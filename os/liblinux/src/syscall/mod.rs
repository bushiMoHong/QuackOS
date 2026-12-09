//! Linux syscall interface — all syscall dispatch logic lives here.

use crate::errno;
use crate::task::TaskStruct;

pub(crate) fn status(result: Result<(), isize>) -> u64 {
    result.err().map_or(0, |err| -err as u64)
}

pub fn dispatch(
    task: &mut TaskStruct,
    nr: usize,
    a0: usize, a1: usize, a2: usize,
    a3: usize, a4: usize, a5: usize,
) -> u64 {
    match nr {
        17  => crate::misc::sys_getcwd(task, a0, a1),
        23  => crate::fs::sys_dup(task, a0),
        24  => crate::fs::sys_dup3(task, a0, a1, a2),
        25  => crate::fs::sys_fcntl(task, a0, a1, a2),
        29  => crate::fs::sys_ioctl(task, a0, a1, a2),
        49  => crate::fs::sys_chdir(task, a0),
        56  => crate::fs::sys_openat(task, a0, a1, a2, a3),
        57  => crate::fs::sys_close(task, a0),
        59  => crate::fs::sys_pipe2(task, a0, a1),
        61  => crate::fs::sys_getdents64(task, a0, a1, a2),
        62  => crate::fs::sys_lseek(task, a0, a1 as isize, a2),
        63  => crate::fs::sys_read(task, a0, a1, a2),
        64  => crate::fs::sys_write(task, a0, a1, a2),
        66  => crate::fs::sys_writev(task, a0, a1, a2),
        67  => crate::fs::sys_pread64(task, a0, a1, a2, a3),
        72  => crate::fs::sys_pselect6(task, a0, [a1, a2, a3], a4, a5),
        78  => crate::fs::sys_readlinkat(task, a0, a1, a2, a3),
        79  => crate::fs::sys_newfstatat(task, a0, a1, a2, a3),
        80  => crate::fs::sys_fstat(task, a0, a1),
        93  => crate::proc::sys_exit(task, a0),
        94  => crate::proc::sys_exit_group(task, a0),
        96  => crate::proc::sys_set_tid_address(task, a0),
        98  => crate::futex::sys_futex(a0, a1, a2, a3, a4, a5),
        101 => status(crate::time::nanosleep(task, a0, a1)),
        102 => status(crate::time::getitimer(a0, a1)),
        103 => status(crate::time::setitimer(a0, a1, a2)),
        113 => status(crate::time::clock_gettime(a0, a1)),
        114 => status(crate::time::clock_getres(a0, a1)),
        115 => status(crate::time::clock_nanosleep(task, a0, a1, a2, a3)),
        124 => crate::proc::sys_sched_yield(),
        129 | 130 => status(crate::signal::signal_self(task, a0, a0, a1)),
        131 => status(crate::signal::signal_self(task, a0, a1, a2)),
        133 => status(crate::signal::sigsuspend(task, a0, a1)),
        134 => status(crate::signal::sigaction(task, a0, a1, a2, a3)),
        135 => status(crate::signal::sigprocmask(task, a0, a1, a2, a3)),
        136 => status(crate::signal::sigpending(task, a0, a1)),
        153 => crate::time::times(a0).unwrap_or_else(|err| -err as u64),
        160 => crate::misc::sys_uname(a0),
        167 => crate::proc::sys_prctl(task, a0, a1, a2, a3, a4),
        169 => status(crate::time::gettimeofday(a0)),
        172 => crate::proc::sys_getpid(task),
        174 => crate::proc::sys_getuid(task),
        175 => crate::proc::sys_geteuid(task),
        176 => crate::proc::sys_getgid(task),
        177 => crate::proc::sys_getegid(task),
        178 => crate::proc::sys_gettid(task),
        214 => crate::mm::sys_brk(task, a0),
        215 => crate::mm::sys_munmap(task, a0, a1),
        #[cfg(target_arch = "aarch64")]
        220 => crate::proc::sys_clone(task, a0, a1, a2, a3, a4),
        #[cfg(target_arch = "riscv64")]
        220 => crate::proc::sys_clone(task, a0, a1, a2, a4, a3),
        221 => crate::proc::sys_execve(task, a0, a1, a2),
        222 => crate::mm::sys_mmap(task, a0, a1, a2, a3, a4, a5),
        226 => crate::mm::sys_mprotect(task, a0, a1, a2),
        233 => crate::mm::sys_madvise(task, a0, a1, a2),
        154 => crate::misc::sys_setpgid(a0, a1),
        155 => crate::misc::sys_getpgid(a0, task.pid),
        260 => crate::proc::sys_wait4(task, a0, a1, a2, a3),
        278 => crate::misc::sys_getrandom(a0, a1, a2),
        439 => crate::misc::sys_faccessat2(),
        _   => u64::from_le_bytes((-(errno::ENOSYS as i64)).to_le_bytes()),
    }
}
