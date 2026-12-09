//! Linux process management syscall implementations.

use crate::task::TaskStruct;
use crate::native;

/// exit_group(status) — syscall 94
pub fn sys_exit_group(_task: &mut TaskStruct, status: usize) -> ! {
    unsafe { native::exit_thread(status); }
}

/// exit(status) — syscall 93
pub fn sys_exit(task: &mut TaskStruct, status: usize) -> ! {
    task.exit_code = status as i32;
    // If clear_child_tid is set, zero it before exit (Linux ABI).
    if task.clear_child_tid != 0 {
        unsafe { *(task.clear_child_tid as *mut u32) = 0; }
    }
    unsafe { native::exit_thread(status); }
}

/// set_tid_address(tidptr) — syscall 96
pub fn sys_set_tid_address(task: &mut TaskStruct, tidptr: usize) -> u64 {
    task.clear_child_tid = tidptr;
    task.pid
}

/// getpid() — syscall 172
pub fn sys_getpid(task: &TaskStruct) -> u64 {
    task.pid
}

/// getuid() — syscall 174
pub fn sys_getuid(task: &TaskStruct) -> u64 {
    task.uid as u64
}

/// geteuid() — syscall 175
pub fn sys_geteuid(task: &TaskStruct) -> u64 {
    task.euid as u64
}

/// getgid() — syscall 176
pub fn sys_getgid(task: &TaskStruct) -> u64 {
    task.gid as u64
}

/// getegid() — syscall 177
pub fn sys_getegid(task: &TaskStruct) -> u64 {
    task.egid as u64
}

/// gettid() — syscall 178
pub fn sys_gettid(task: &TaskStruct) -> u64 {
    task.pid
}

/// sched_yield() — syscall 124
pub fn sys_sched_yield() -> u64 {
    unsafe { crate::native::yield_cpu(); }
    0
}

/// prctl(option, arg2, arg3, arg4, arg5) — syscall 167
///
/// Minimal implementation covering common operations.
#[allow(non_upper_case_globals)]
pub fn sys_prctl(task: &mut TaskStruct, option: usize, arg2: usize, _arg3: usize, _arg4: usize, _arg5: usize) -> u64 {
    // PR_SET_NAME (15) — set process name
    const PR_SET_NAME: usize = 15;
    // PR_GET_NAME (16) — get process name
    const PR_GET_NAME: usize = 16;
    // PR_SET_SECCOMP (22) — set seccomp mode
    const PR_SET_SECCOMP: usize = 22;
    // PR_CAPBSET_DROP (24) — drop capability
    const PR_CAPBSET_DROP: usize = 24;
    // PR_SET_NO_NEW_PRIVS (36) — set no_new_privs
    const PR_SET_NO_NEW_PRIVS: usize = 36;
    // PR_GET_NO_NEW_PRIVS (39) — get no_new_privs
    const PR_GET_NO_NEW_PRIVS: usize = 39;
    // PR_SET_VMA (0x53564d41) — set VMA properties
    const PR_SET_VMA: usize = 0x53564d41;

    match option {
        PR_SET_NAME => 0,
        PR_GET_NAME => {
            // Write placeholder process name to *arg2
            if arg2 != 0 {
                unsafe {
                    let name = b"quackos\0";
                    core::ptr::copy_nonoverlapping(name.as_ptr(), arg2 as *mut u8, name.len());
                }
            }
            0
        }
        PR_SET_NO_NEW_PRIVS => {
            task.no_new_privs = true;
            0
        }
        PR_GET_NO_NEW_PRIVS => task.no_new_privs as u64,
        PR_SET_SECCOMP => 0, // accept but ignore
        PR_CAPBSET_DROP => 0,
        PR_SET_VMA => 0,
        _ => (-crate::errno::EINVAL as u64),
    }
}

/// clone(flags, child_sp, parent_tid, child_tid, tls) — syscall 220
///
/// Creates a child process that shares a copy of the parent's address space.
/// The kernel handles page table cloning and thread creation.
/// Returns: liblinux child PID in parent, 0 in child.
pub fn sys_clone(task: &mut TaskStruct, flags: usize, child_sp: usize,
                 parent_tid: usize, child_tid: usize, tls: usize) -> u64 {
    // The child copies liblinux's memory during clone. Pending signals
    // belong to the parent, while masks and dispositions are inherited.
    let pending = task.signals.take_pending();
    let ret = unsafe { native::clone(flags, child_sp, parent_tid, child_tid, tls) };
    task.signals.restore_pending(pending);
    if ret <= 0 {
        return ret as u64; // 0 = child, negative = error
    }
    // Parent: map kernel ThreadId → liblinux PID
    let tid = ret as u32;
    task.alloc_child_pid(tid)
}

/// execve(path, argv, envp) — syscall 221
///
/// Replaces the current process image with a new ELF loaded from `path`.
/// Reads the ELF via IPC, then calls the kernel's sys_exec to perform the
/// address-space replacement.
pub fn sys_execve(task: &TaskStruct, path_ptr: usize, argv_ptr: usize, envp_ptr: usize) -> u64 {
    match exec_program(task, path_ptr, argv_ptr, envp_ptr) {
        Ok(()) => 0,
        Err(e) => -e as u64,
    }
}

fn exec_program(task: &TaskStruct, path_ptr: usize, argv_ptr: usize, envp_ptr: usize) -> Result<(), isize> {
    use crate::{bootinfo::BootInfo, elf, errno, fs, ipc};

    #[cfg(target_arch = "aarch64")]
    let stack_top = 0x7FFF_FFF1_0000;
    #[cfg(target_arch = "riscv64")]
    let stack_top = 0x7FFF_F000;

    let mut path = [0u8; ipc::FS_OPEN_PATH_MAX];
    let path = fs::resolve_fs_path(task, fs::AT_FDCWD, path_ptr, &mut path)?;
    let mut info = BootInfo::new(stack_top);
    info.exec_path[..path.len()].copy_from_slice(path.as_bytes());
    info.cwd = task.cwd;
    task.signals.save_exec(&mut info);
    info.argc = copy_exec_strings(argv_ptr, &mut info.argv_buf)?.0 as u64;
    info.env_size = copy_exec_strings(envp_ptr, &mut info.env)?.1;

    let mut resolved = [0u8; 256];
    let program = ExecImage::read(path, task.mmap_base, Some(&mut resolved[..255]))?;
    if resolved[0] != 0 {
        info.exec_path = resolved;
    }
    let elf = elf::parse_elf(program.bytes()).map_err(|_| errno::ENOEXEC)?;
    let interpreter = match elf::interpreter_path(&elf).map_err(|_| errno::ENOEXEC)? {
        Some(path) => Some(ExecImage::read(path, program.base + program.mapped_size, None)?),
        None => None,
    };
    let (interp_ptr, interp_len) = interpreter.as_ref().map_or((0, 0), |im| (im.base, im.size));

    let ret = unsafe {
        native::exec(program.base, program.size, stack_top, &info as *const BootInfo as usize,
                     interp_ptr, interp_len)
    };
    if ret < 0 { Err(-ret) } else { Ok(()) }
}

/// Copy a bounded Linux argv or envp vector as consecutive NUL-terminated strings.
fn copy_exec_strings(vector: usize, out: &mut [u8]) -> Result<(usize, usize), isize> {
    if vector == 0 {
        return Ok((0, 0));
    }
    let mut used = 0;
    for index in 0..=128 {
        let string = unsafe { (vector as *const *const u8).add(index).read() };
        if string.is_null() {
            return Ok((index, used));
        }
        if index == 128 {
            break;
        }
        let mut length = 0;
        loop {
            let slot = out.get_mut(used).ok_or(crate::errno::E2BIG)?;
            let byte = unsafe { string.add(length).read() };
            *slot = byte;
            used += 1;
            length += 1;
            if byte == 0 {
                break;
            }
        }
    }
    Err(crate::errno::E2BIG)
}

struct ExecImage {
    base: usize,
    size: usize,
    mapped_size: usize,
}

impl ExecImage {
    fn read(path: &str, base: usize, resolved: Option<&mut [u8]>) -> Result<Self, isize> {
        use crate::{errno, ipc};

        if path.len() > ipc::FS_OPEN_PATH_MAX {
            return Err(errno::ENAMETOOLONG);
        }
        let fid = ipc::fs_open(path)?;
        if let Some(out) = resolved {
            if ipc::fs_resolved_path(fid, out).is_err() {
                out.fill(0);
            }
        }
        let result = Self::read_open_file(fid, base);
        ipc::fs_close(fid).ok();
        result
    }

    fn read_open_file(fid: u64, base: usize) -> Result<Self, isize> {
        use crate::{errno, ipc};
        const PAGE_SIZE: usize = 4096;
        let size = ipc::fs_fstat(fid)?.size as usize;
        if size == 0 || size > 16 * 1024 * 1024 {
            return Err(errno::ENOEXEC);
        }
        let mut image = Self { base, size, mapped_size: 0 };
        for offset in (0..size).step_by(PAGE_SIZE) {
            let ret = unsafe { native::map_new_page(base + offset, 3, false) };
            if ret < 0 {
                return Err(-ret);
            }
            image.mapped_size += PAGE_SIZE;
        }
        let data = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, size) };
        let mut copied = 0;
        while copied < size {
            let count = ipc::fs_read(fid, &mut data[copied..])?;
            if count == 0 {
                return Err(errno::ENOEXEC);
            }
            copied += count;
        }
        Ok(image)
    }

    fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.base as *const u8, self.size) }
    }
}

impl Drop for ExecImage {
    fn drop(&mut self) {
        for offset in (0..self.mapped_size).step_by(4096) {
            unsafe { native::unmap_page(self.base + offset); }
        }
    }
}

/// wait4(pid, wstatus, options, rusage) — syscall 260.
pub fn sys_wait4(task: &mut TaskStruct, pid: usize, wstatus: usize, options: usize, _rusage: usize) -> u64 {
    use crate::errno;
    const WNOHANG: usize = 1;
    let target = match pid as i32 {
        -1 | 0 => 0,
        pid if pid > 0 => match task.child_tid(pid as u64) {
            Some(tid) => tid as usize,
            None => return -errno::ECHILD as u64,
        },
        _ => return -errno::ENOSYS as u64,
    };
    if wstatus != 0 && native::check_memory(wstatus, core::mem::size_of::<i32>(), true).is_err() {
        return -errno::EFAULT as u64;
    }
    loop {
        let (ret, status) = unsafe { native::poll_child(target) };
        if ret == -errno::EAGAIN {
            if options & WNOHANG != 0 {
                return 0;
            }
            if task.signals.has_deliverable() {
                return -errno::EINTR as u64;
            }
            unsafe { native::yield_cpu(); }
            continue;
        }
        if ret < 0 {
            return ret as u64;
        }
        let pid = task.take_child_pid(ret as u32).unwrap_or(ret as u64);
        if wstatus != 0 {
            unsafe { (wstatus as *mut i32).write_unaligned(status as i32); }
        }
        return pid;
    }
}
