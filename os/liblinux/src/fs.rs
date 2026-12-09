//! Linux file I/O syscall implementations.
//!
//! Each function translates a Linux syscall into one or more FsServer IPC
//! calls, using the per-process fd table stored in `TaskStruct`.
//! fds 0/1/2 are pre-reserved as UART-backed Console (tty) entries.

use crate::errno;
use crate::fd_table::{FdKind, MAX_FDS};
use crate::ipc;
use crate::task::TaskStruct;

/// Fixed user-space address where the kernel writes BootInfo (must match
/// elf_loader::BOOTINFO_VA and liblinux's main.rs).
use crate::BOOTINFO_ADDR;

// Linux open flags (partial)
pub const O_RDONLY: u32 = 0x0000;
pub const O_WRONLY: u32 = 0x0001;
pub const O_RDWR:   u32 = 0x0002;
pub const O_CREAT:  u32 = 0x0040;
pub const O_TRUNC:  u32 = 0x0200;
pub const O_APPEND: u32 = 0x0400;

/// write(fd, buf, count) — syscall 64
pub fn sys_write(_task: &mut TaskStruct, fd: usize, buf_ptr: usize, count: usize) -> u64 {
    match _task.fd_table.get(fd) {
        Some(FdKind::Console) => {
            if fd == 0 {
                return (-errno::EBADF as u64);
            }
            let len = count.min(4096);
            let ret = unsafe { crate::native::console_write(buf_ptr as *const u8, len) };
            if ret < 0 {
                (-crate::errno::EIO as u64)
            } else {
                ret as u64
            }
        }
        Some(FdKind::File(fid)) => {
            let len = count.min(4096);
            let mut tmp = [0u8; 4096];
            unsafe { core::ptr::copy_nonoverlapping(buf_ptr as *const u8, tmp.as_mut_ptr(), len); }
            match ipc::fs_write(fid, &tmp[..len]) {
                Ok(n) => n as u64,
                Err(e) => (-e as u64),
            }
        }
        Some(FdKind::PipeWrite(idx)) => {
            pipe_write(_task, idx, buf_ptr, count)
        }
        _ => (-errno::EBADF as u64),
    }
}

/// read(fd, buf, count) — syscall 63
pub fn sys_read(_task: &mut TaskStruct, fd: usize, buf_ptr: usize, count: usize) -> u64 {
    match _task.fd_table.get(fd) {
        Some(FdKind::Console) => {
            if count == 0 { return 0; }
            let lflag = _task.termios.lflag;
            if lflag & 0x0002 != 0 {
                console_read_canonical(_task, buf_ptr, count)
            } else {
                console_read_raw(_task, buf_ptr, count)
            }
        }
        Some(FdKind::File(fid)) => {
            let len = count.min(4096);
            let mut tmp = [0u8; 4096];
            match ipc::fs_read(fid, &mut tmp[..len]) {
                Ok(n) => {
                    unsafe { core::ptr::copy_nonoverlapping(tmp.as_ptr(), buf_ptr as *mut u8, n); }
                    n as u64
                }
                Err(e) => (-e as u64),
            }
        }
        Some(FdKind::PipeRead(idx)) => {
            pipe_read(_task, idx, buf_ptr, count)
        }
        _ => (-errno::EBADF as u64),
    }
}

/// pread64(fd, buf, count, offset) — syscall 67.
pub fn sys_pread64(task: &TaskStruct, fd: usize, addr: usize, count: usize, offset: usize) -> u64 {
    let Some(fid) = task.fd_table.get_fid(fd) else { return -errno::EBADF as u64; };
    if offset > isize::MAX as usize {
        return -errno::EINVAL as u64;
    }
    if count == 0 {
        return 0;
    }
    if addr == 0 {
        return -errno::EFAULT as u64;
    }
    let buf = unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, count.min(0x7fff_f000)) };
    match ipc::fs_read_at(fid, buf, offset) {
        Ok(n) => n as u64,
        Err(err) => -err as u64,
    }
}

/// openat(dirfd, path, flags, mode) — syscall 56 (openat is 56 on aarch64)
pub fn sys_openat(task: &mut TaskStruct, dirfd: usize, path_ptr: usize, flags: usize, _mode: usize) -> u64 {
    let mut path = [0u8; ipc::FS_OPEN_PATH_MAX];
    let path_str = match resolve_fs_path(task, dirfd as i32, path_ptr, &mut path) {
        Ok(path) => path,
        Err(e) => return -e as u64,
    };

    match ipc::fs_open(path_str) {
        Ok(fid) => {
            if let Some(fd) = task.fd_table.alloc_file(fid, flags as u32) {
                fd as u64
            } else {
                ipc::fs_close(fid).ok();
                (-errno::EMFILE as u64)
            }
        }
        Err(e) => (-e as u64),
    }
}

/// close(fd) — syscall 57
pub fn sys_close(task: &mut TaskStruct, fd: usize) -> u64 {
    match task.fd_table.close_kind(fd) {
        Some(FdKind::Console) => 0,
        Some(FdKind::File(fid)) => {
            ipc::fs_close(fid).ok();
            0
        }
        Some(FdKind::PipeRead(idx)) => {
            if let Some(ref mut pipe) = task.pipes[idx] {
                pipe.readers -= 1;
                if pipe.readers == 0 && pipe.writers == 0 {
                    task.pipes[idx] = None;
                }
            }
            0
        }
        Some(FdKind::PipeWrite(idx)) => {
            if let Some(ref mut pipe) = task.pipes[idx] {
                pipe.writers -= 1;
                if pipe.readers == 0 && pipe.writers == 0 {
                    task.pipes[idx] = None;
                }
            }
            0
        }
        _ => (-errno::EBADF as u64),
    }
}

// Terminal ioctl constants
const TCGETS: usize     = 0x5401;
const TCSETS: usize     = 0x5402;
const TCSETSW: usize    = 0x5403;
const TCSETSF: usize    = 0x5404;
const TCGETS2: usize    = 0x802c_542a;
const TCSETS2: usize    = 0x402c_542b;
const TCSETSW2: usize   = 0x402c_542c;
const TCSETSF2: usize   = 0x402c_542d;
const TIOCGWINSZ: usize = 0x5413;
const TIOCSWINSZ: usize = 0x5414;
const TIOCGPGRP: usize  = 0x540F;
const TIOCSPGRP: usize  = 0x5410;

// termios flag bits we honor
const ICRNL: u32 = 0x0100; // c_iflag: translate CR → NL on input
const ECHO:  u32 = 0x0008; // c_lflag: echo input characters

/// Linux asm-generic termios2. The legacy termios ioctls use its first 36 bytes.
#[repr(C)]
pub struct ConsoleTermios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
    ispeed: u32,
    ospeed: u32,
}

impl ConsoleTermios {
    pub const DEFAULT: Self = Self {
        iflag: ICRNL | 0x0400, // IXON
        oflag: 0x0005, // OPOST | ONLCR
        cflag: 0x04bf, // B38400 | CS8 | CREAD | HUPCL
        lflag: 0x8a3b, // ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN
        line: 0,
        cc: [
            0x03, 0x1c, 0x7f, 0x15, 0x04, 0x00, 0x01, 0x00,
            0x11, 0x13, 0x1a, 0x00, 0x12, 0x0f, 0x17, 0x16,
            0x00, 0x00, 0x00,
        ],
        ispeed: 38_400,
        ospeed: 38_400,
    };
}

const TERMIOS_LEN: usize = core::mem::offset_of!(ConsoleTermios, ispeed);
const TERMIOS2_LEN: usize = core::mem::size_of::<ConsoleTermios>();
const _: () = assert!(TERMIOS_LEN == 36 && TERMIOS2_LEN == 44);

/// Canonical (line-edited) console read.  Builds a full line in the task's
/// pending buffer — handling erase and echo locally — and only delivers
/// bytes to the caller once Enter is seen.  Partial deliveries (e.g. bash's
/// `read` builtin doing 1-byte reads) resume from the pending buffer.
fn console_read_canonical(task: &mut TaskStruct, buf_ptr: usize, count: usize) -> u64 {
    // Deliver leftover bytes from a previously completed line first.
    if task.line_pos < task.line_len {
        let avail = task.line_len - task.line_pos;
        let n = avail.min(count);
        unsafe {
            core::ptr::copy_nonoverlapping(
                task.line_buf.as_ptr().add(task.line_pos), buf_ptr as *mut u8, n);
        }
        task.line_pos += n;
        return n as u64;
    }

    let iflag = task.termios.iflag;
    let lflag = task.termios.lflag;
    let echo_on = lflag & ECHO != 0;

    let mut line = [0u8; 4096];
    let mut len = 0usize;

    loop {
        let mut b = 0u8;
        let n = unsafe { crate::native::console_read(&mut b, 1) };
        if n < 0 { return (-errno::EIO as u64); }
        if n == 0 {
            if task.signals.has_deliverable() {
                if len == 0 {
                    return -errno::EINTR as u64;
                }
                break;
            }
            unsafe { crate::native::yield_cpu(); }
            continue;
        }

        if b == b'\r' && iflag & ICRNL != 0 {
            b = b'\n';
        }

        match b {
            0x7F | 0x08 => {
                // Backspace: erase last char from the line and the screen.
                if len > 0 {
                    len -= 1;
                    if echo_on {
                        unsafe { crate::native::console_write(b"\x08 \x08".as_ptr(), 3); }
                    }
                }
            }
            0x04 => {
                // ^D (VEOF): empty line → EOF; otherwise deliver what we have.
                if len == 0 { return 0; }
                break;
            }
            b'\n' => {
                line[len] = b'\n';
                len += 1;
                if echo_on {
                    unsafe { crate::native::console_write(b"\n".as_ptr(), 1); }
                }
                break;
            }
            _ => {
                if len < line.len() - 1 {
                    line[len] = b;
                    len += 1;
                    if echo_on {
                        unsafe { crate::native::console_write(&b, 1); }
                    }
                }
            }
        }
    }

    task.line_buf[..len].copy_from_slice(&line[..len]);
    task.line_len = len;
    task.line_pos = 0;

    let n = len.min(count);
    unsafe { core::ptr::copy_nonoverlapping(line.as_ptr(), buf_ptr as *mut u8, n); }
    task.line_pos = n;
    n as u64
}

/// Raw-mode console read: deliver bytes as they arrive, no line editing.
/// ICRNL/ECHO are still honored if the application left them enabled.
fn console_read_raw(task: &mut TaskStruct, buf_ptr: usize, count: usize) -> u64 {
    let iflag = task.termios.iflag;
    let lflag = task.termios.lflag;
    let len = count.min(4096);
    let mut tmp = [0u8; 4096];
    loop {
        let n = unsafe { crate::native::console_read(tmp.as_mut_ptr(), len) };
        if n < 0 { return (-errno::EIO as u64); }
        if n == 0 {
            if task.signals.has_deliverable() {
                return -errno::EINTR as u64;
            }
            unsafe { crate::native::yield_cpu(); }
            continue;
        }
        let n = n as usize;
        if iflag & ICRNL != 0 {
            for b in tmp[..n].iter_mut() {
                if *b == b'\r' { *b = b'\n'; }
            }
        }
        if lflag & ECHO != 0 {
            // Translate backspace to BS-SP-BS for visual erase.
            let mut eb = [0u8; 4096];
            let mut ei = 0;
            for &b in &tmp[..n] {
                if b == 0x7F || b == 0x08 {
                    eb[ei] = 0x08; ei += 1;
                    eb[ei] = b' '; ei += 1;
                    eb[ei] = 0x08; ei += 1;
                } else {
                    eb[ei] = b; ei += 1;
                }
            }
            unsafe { crate::native::console_write(eb.as_ptr(), ei); }
        }
        unsafe { core::ptr::copy_nonoverlapping(tmp.as_ptr(), buf_ptr as *mut u8, n); }
        return n as u64;
    }
}

fn console_ioctl(task: &mut TaskStruct, request: usize, arg: usize) -> isize {
    match request {
        TCGETS | TCGETS2 => {
            if arg == 0 {
                return -errno::EFAULT;
            }
            let len = if request == TCGETS { TERMIOS_LEN } else { TERMIOS2_LEN };
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (&raw const task.termios).cast::<u8>(), arg as *mut u8, len,
                );
            }
            0
        }
        TCSETS | TCSETSW | TCSETSF | TCSETS2 | TCSETSW2 | TCSETSF2 => {
            if arg == 0 {
                return -errno::EFAULT;
            }
            let len = match request {
                TCSETS | TCSETSW | TCSETSF => TERMIOS_LEN,
                _ => TERMIOS2_LEN,
            };
            unsafe {
                core::ptr::copy_nonoverlapping(
                    arg as *const u8, (&raw mut task.termios).cast::<u8>(), len,
                );
            }
            0
        }
        TIOCGWINSZ => {
            // winsize: ws_row(u16) ws_col(u16) ws_xpixel(u16) ws_ypixel(u16)
            if arg != 0 {
                unsafe {
                    core::ptr::write_bytes(arg as *mut u8, 0, 8);
                    core::ptr::write_volatile(arg as *mut u16, 24);
                    core::ptr::write_volatile((arg + 2) as *mut u16, 80);
                }
            }
            0
        }
        TIOCSWINSZ => 0,
        TIOCGPGRP => {
            if arg != 0 {
                unsafe { core::ptr::write_volatile(arg as *mut i32, task.pid as i32); }
            }
            0
        }
        TIOCSPGRP => 0,
        _ => (-crate::errno::ENOTTY) as isize,
    }
}

/// pselect6 temporarily installs a signal mask while waiting for descriptors.
pub fn sys_pselect6(task: &mut TaskStruct, nfds: usize, sets: [usize; 3], timeout: usize, mask_arg: usize) -> u64 {
    let original = if mask_arg == 0 {
        None
    } else {
        let [set, size] = match crate::native::read_user::<[usize; 2]>(mask_arg) {
            Ok(pair) => pair,
            Err(err) => return -err as u64,
        };
        if set == 0 {
            None
        } else {
            if size != 8 {
                return -errno::EINVAL as u64;
            }
            let mask = match crate::native::read_user(set) {
                Ok(mask) => mask,
                Err(err) => return -err as u64,
            };
            Some(task.signals.replace_mask(mask))
        }
    };
    let result = pselect(task, nfds, sets, timeout);
    if let Some(mask) = original {
        task.signals.finish_wait_mask(mask, result == -errno::EINTR as u64);
    }
    result
}

fn pselect(task: &TaskStruct, nfds: usize, sets: [usize; 3], timeout: usize) -> u64 {
    if nfds > MAX_FDS {
        return -errno::EINVAL as u64;
    }

    const NS_PER_SEC: u64 = 1_000_000_000;
    let deadline = if timeout == 0 {
        None
    } else {
        let ts = timeout as *const i64;
        let (sec, nsec) = unsafe { (ts.read(), ts.add(1).read()) };
        if sec < 0 || !(0..NS_PER_SEC as i64).contains(&nsec) {
            return -errno::EINVAL as u64;
        }
        let duration = (sec as u64).saturating_mul(NS_PER_SEC).saturating_add(nsec as u64);
        Some(crate::native::monotonic_time_ns().saturating_add(duration))
    };

    const WORD_BITS: usize = u64::BITS as usize;
    const SET_WORDS: usize = MAX_FDS.div_ceil(WORD_BITS);
    let words = nfds.div_ceil(WORD_BITS);
    let mut requested = [[0u64; SET_WORDS]; 3];
    for (ptr, set) in sets.into_iter().zip(requested.iter_mut()) {
        if ptr != 0 {
            unsafe { core::ptr::copy_nonoverlapping(ptr as *const u64, set.as_mut_ptr(), words); }
        }
    }

    loop {
        let mut ready = [[0u64; SET_WORDS]; 3];
        let mut console_ready = None;
        let mut count = 0;
        for fd in 0..nfds {
            let word = fd / WORD_BITS;
            let bit = 1 << (fd % WORD_BITS);
            let [read, write, exception] = requested.each_ref().map(|set| set[word] & bit != 0);
            if !read && !write && !exception {
                continue;
            }
            let Some(kind) = task.fd_table.get(fd) else {
                return -errno::EBADF as u64;
            };
            let (readable, writable) = match kind {
                FdKind::Console => (
                    read && *console_ready.get_or_insert_with(|| {
                        task.line_pos < task.line_len || crate::native::console_read_ready()
                    }),
                    true,
                ),
                FdKind::File(_) => (true, true),
                FdKind::PipeRead(idx) => (
                    task.pipes[idx].as_ref().is_some_and(|pipe| pipe.byte_count > 0 || pipe.writers == 0),
                    false,
                ),
                FdKind::PipeWrite(idx) => (
                    false,
                    task.pipes[idx].as_ref().is_some_and(|pipe| pipe.byte_count < pipe.buf.len() || pipe.readers == 0),
                ),
                FdKind::Free => (false, false),
            };
            if read && readable {
                ready[0][word] |= bit;
                count += 1;
            }
            if write && writable {
                ready[1][word] |= bit;
                count += 1;
            }
        }

        let remaining = deadline.map(|end| end.saturating_sub(crate::native::monotonic_time_ns()));
        let interrupted = count == 0 && remaining != Some(0) && task.signals.has_deliverable();
        if count != 0 || remaining == Some(0) || interrupted {
            if !interrupted {
                for (ptr, set) in sets.into_iter().zip(ready.iter()) {
                    if ptr != 0 {
                        unsafe { core::ptr::copy_nonoverlapping(set.as_ptr(), ptr as *mut u64, words); }
                    }
                }
            }
            if let Some(ns) = remaining {
                let ts = timeout as *mut u64;
                unsafe {
                    ts.write(ns / NS_PER_SEC);
                    ts.add(1).write(ns % NS_PER_SEC);
                }
            }
            return if interrupted { -errno::EINTR as u64 } else { count };
        }
        unsafe { crate::native::yield_cpu(); }
    }
}

/// ioctl(fd, request, arg) — syscall 29
pub fn sys_ioctl(task: &mut TaskStruct, fd: usize, request: usize, arg: usize) -> u64 {
    match task.fd_table.get(fd) {
        Some(FdKind::Console) => {
            let ret = console_ioctl(task, request, arg);
            ret as u64 // negative values are already -errno
        }
        _ => (-crate::errno::ENOTTY as u64),
    }
}

/// writev(fd, iov, iovcnt) — syscall 66
pub fn sys_writev(task: &mut TaskStruct, fd: usize, iov: usize, iovcnt: usize) -> u64 {
    let mut total: u64 = 0;
    for i in 0..iovcnt {
        let base = unsafe { *((iov + i * 16) as *const usize) };
        let len  = unsafe { *((iov + i * 16 + 8) as *const usize) };
        if len == 0 { continue; }
        let n = sys_write(task, fd, base, len);
        if (n as i64) < 0 {
            return n;
        }
        total += n;
    }
    total
}

/// fstat(fd, statbuf) — syscall 80
pub fn sys_fstat(task: &TaskStruct, fd: usize, statbuf_ptr: usize) -> u64 {
    sys_fstat_fd(task, fd, statbuf_ptr)
}

/// lseek(fd, offset, whence) — syscall 62
pub fn sys_lseek(task: &mut TaskStruct, fd: usize, offset: isize, whence: usize) -> u64 {
    if let Some(fid) = task.fd_table.get_fid(fd) {
        match ipc::fs_lseek(fid, offset, whence as u8) {
            Ok(pos) => pos as u64,
            Err(e) => (-e as u64),
        }
    } else {
        (-errno::EBADF as u64)
    }
}

/// dup(oldfd) — syscall 23
pub fn sys_dup(task: &mut TaskStruct, oldfd: usize) -> u64 {
    // Allocate the lowest free fd pointing to the same object as oldfd.
    let entry = match task.fd_table.get(oldfd) {
        Some(kind) => kind,
        _ => return (-errno::EBADF as u64),
    };
    match task.fd_table.alloc_kind(entry, 0) {
        Some(newfd) => newfd as u64,
        None => (-errno::EMFILE as u64),
    }
}

/// dup3(oldfd, newfd, flags) — syscall 24
pub fn sys_dup3(task: &mut TaskStruct, oldfd: usize, newfd: usize, _flags: usize) -> u64 {
    if oldfd == newfd { return (-errno::EINVAL as u64); }
    let entry = match task.fd_table.get(oldfd) {
        Some(kind) => kind,
        _ => return (-errno::EBADF as u64),
    };
    // Close newfd first if open, then assign
    task.fd_table.close(newfd);
    task.fd_table.alloc_kind(entry, 0);
    newfd as u64
}

/// chdir(path) — syscall 49
pub fn sys_chdir(task: &mut TaskStruct, path_ptr: usize) -> u64 {
    let mut path = [0u8; 256];
    let len = unsafe {
        let mut l = 0;
        while l < 256 {
            let b = *((path_ptr as *const u8).add(l));
            if b == 0 { break; }
            path[l] = b;
            l += 1;
        }
        l
    };
    if len == 0 { return 0; }

    // Build the raw absolute path
    let mut raw = [0u8; 256];
    let raw_len: usize;
    if path[0] != b'/' {
        let cwd_end = task.cwd.iter().position(|&b| b == 0).unwrap_or(256);
        let cwd_len = cwd_end.min(254);
        raw[..cwd_len].copy_from_slice(&task.cwd[..cwd_len]);
        let mut wp = cwd_len;
        if wp > 0 && raw[wp - 1] != b'/' {
            raw[wp] = b'/'; wp += 1;
        }
        let copy = len.min(255 - wp);
        raw[wp..wp + copy].copy_from_slice(&path[..copy]);
        wp += copy;
        raw_len = wp;
    } else {
        let copy = len.min(255);
        raw[..copy].copy_from_slice(&path[..copy]);
        raw_len = copy;
    }

    // Canonicalize: resolve . and .. components.
    // Store (byte_offset, byte_len) for each valid component.
    let mut comp_off: [usize; 64] = [0; 64];
    let mut comp_len: [usize; 64] = [0; 64];
    let mut depth: usize = 0;
    let mut pos = 0usize;

    while pos < raw_len {
        // Skip slashes
        while pos < raw_len && raw[pos] == b'/' { pos += 1; }
        if pos >= raw_len { break; }

        // Find end of this component
        let start = pos;
        while pos < raw_len && raw[pos] != b'/' { pos += 1; }
        let comp = &raw[start..pos];

        if comp == b"." {
            // skip
        } else if comp == b".." {
            if depth > 0 { depth -= 1; }
        } else {
            if depth < 64 {
                comp_off[depth] = start;
                comp_len[depth] = comp.len();
                depth += 1;
            }
        }
    }

    // Rebuild canonical path
    let mut cwd = [0u8; 256];
    let mut wp = 0usize;
    if depth == 0 {
        cwd[0] = b'/';
        wp = 1;
    } else {
        for i in 0..depth {
            cwd[wp] = b'/';
            wp += 1;
            let cl = comp_len[i].min(255 - wp);
            cwd[wp..wp + cl].copy_from_slice(&raw[comp_off[i]..comp_off[i] + cl]);
            wp += cl;
        }
    }

    task.cwd = [0u8; 256];
    task.cwd[..wp].copy_from_slice(&cwd[..wp]);

    let bootinfo_cwd = (BOOTINFO_ADDR + 2104) as *mut u8;
    unsafe {
        let mut i = 0usize;
        while i < wp {
            core::ptr::write_volatile(bootinfo_cwd.add(i), cwd[i]);
            i += 1;
        }
        core::ptr::write_volatile(bootinfo_cwd.add(wp), 0u8);
    }

    0
}

/// getdents64(fd, buf, count) — syscall 61
pub fn sys_getdents64(task: &TaskStruct, fd: usize, buf_ptr: usize, count: usize) -> u64 {
    if let Some(fid) = task.fd_table.get_fid(fd) {
        let len = count.min(4096);
        let mut tmp = [0u8; 4096];
        match ipc::fs_getdents(fid, &mut tmp[..len]) {
            Ok(n) => {
                unsafe { core::ptr::copy_nonoverlapping(tmp.as_ptr(), buf_ptr as *mut u8, n); }
                n as u64
            }
            Err(e) => (-e as u64),
        }
    } else {
        (-errno::EBADF as u64)
    }
}

/// readlinkat(dfd, path, buf, bufsize) — syscall 78
pub fn sys_readlinkat(task: &TaskStruct, dfd: usize, path_ptr: usize, buf_ptr: usize, bufsize: usize) -> u64 {
    if bufsize == 0 {
        return -errno::EINVAL as u64;
    }
    if buf_ptr == 0 {
        return -errno::EFAULT as u64;
    }
    let mut path = [0u8; ipc::FS_OPEN_PATH_MAX];
    let path = match resolve_fs_path(task, dfd as i32, path_ptr, &mut path) {
        Ok(path) => path,
        Err(err) => return -err as u64,
    };

    let mut target = [0u8; 256];
    let link = if path == "/proc/self/exe" {
        // glibc reads this link to expand $ORIGIN in DT_RUNPATH.
        let info = unsafe { &*(BOOTINFO_ADDR as *const crate::bootinfo::BootInfo) };
        let length = info.exec_path.iter().position(|&byte| byte == 0).unwrap_or(info.exec_path.len());
        if length == 0 {
            return -errno::ENOENT as u64;
        }
        &info.exec_path[..length]
    } else {
        match ipc::fs_readlink(path, &mut target) {
            Ok(length) => &target[..length.min(target.len())],
            Err(err) => return -err as u64,
        }
    };
    let count = link.len().min(bufsize);
    unsafe { core::ptr::copy_nonoverlapping(link.as_ptr(), buf_ptr as *mut u8, count); }
    count as u64
}

/// newfstatat(dfd, path, statbuf, flags) — syscall 79
/// Implemented as open + fstat + close directly via IPC.
pub fn sys_newfstatat(task: &TaskStruct, dfd: usize, path_ptr: usize, statbuf_ptr: usize, flags: usize) -> u64 {
    const AT_SYMLINK_NOFOLLOW: usize = 0x100;
    const AT_EMPTY_PATH: usize = 0x1000;

    if flags & AT_EMPTY_PATH != 0
        && (path_ptr == 0 || unsafe { (path_ptr as *const u8).read() } == 0)
    {
        return sys_fstat_fd(task, dfd, statbuf_ptr);
    }

    let mut path = [0u8; ipc::FS_OPEN_PATH_MAX];
    let path = match resolve_fs_path(task, dfd as i32, path_ptr, &mut path) {
        Ok(path) => path,
        Err(e) => return -e as u64,
    };

    let opened = if flags & AT_SYMLINK_NOFOLLOW != 0 {
        ipc::fs_open_nofollow(path)
    } else {
        ipc::fs_open(path)
    };
    match opened {
        Ok(fid) => {
            let ret = write_file_stat(fid, statbuf_ptr);
            ipc::fs_close(fid).ok();
            ret
        }
        Err(e) => -e as u64,
    }
}

pub(crate) const AT_FDCWD: i32 = -100;

/// Join paths relative to the process cwd before sending them to the FsServer.
pub(crate) fn resolve_fs_path<'a>(
    task: &TaskStruct,
    dfd: i32,
    path_ptr: usize,
    path: &'a mut [u8; ipc::FS_OPEN_PATH_MAX],
) -> Result<&'a str, isize> {
    if path_ptr == 0 {
        return Err(errno::EFAULT);
    }
    let mut src = path_ptr as *const u8;
    let first = unsafe { src.read() };
    if first == 0 {
        return Err(errno::ENOENT);
    }

    let mut len = 0;
    if dfd == AT_FDCWD && first != b'/' {
        let cwd = task.cwd.split(|&byte| byte == 0).next().unwrap_or_default();
        len = cwd.len();
        if len >= path.len() {
            return Err(errno::ENAMETOOLONG);
        }
        path[..len].copy_from_slice(cwd);
        if !cwd.ends_with(b"/") {
            path[len] = b'/';
            len += 1;
        }
    }
    loop {
        let byte = unsafe { src.read() };
        if byte == 0 {
            break;
        }
        if len == path.len() {
            return Err(errno::ENAMETOOLONG);
        }
        path[len] = byte;
        len += 1;
        src = unsafe { src.add(1) };
    }
    core::str::from_utf8(&path[..len]).map_err(|_| errno::EINVAL)
}

fn write_file_stat(fid: u64, statbuf: usize) -> u64 {
    let stat = match ipc::fs_fstat(fid) {
        Ok(stat) => stat,
        Err(e) => return -e as u64,
    };
    // Linux asm-generic stat is shared by AArch64 and RV64.
    unsafe {
        core::ptr::write_bytes(statbuf as *mut u8, 0, 128);
        *(statbuf as *mut u64) = stat.dev;
        *((statbuf + 8) as *mut u64) = stat.ino;
        *((statbuf + 16) as *mut u32) = stat.mode;
        *((statbuf + 20) as *mut u32) = stat.nlink;
        *((statbuf + 48) as *mut u64) = stat.size;
        *((statbuf + 56) as *mut u32) = stat.blksize;
    }
    0
}

/// Write stat to user buffer (shared by fstat and newfstatat Console path).
fn sys_fstat_fd(task: &TaskStruct, fd: usize, statbuf_ptr: usize) -> u64 {
    match task.fd_table.get(fd) {
        Some(FdKind::Console) => {
            unsafe {
                core::ptr::write_bytes(statbuf_ptr as *mut u8, 0, 128);
                *((statbuf_ptr + 16) as *mut u32) = 0x2000 | 0o620;
                *((statbuf_ptr + 20) as *mut u32) = 1;
                *((statbuf_ptr + 32) as *mut u64) = (5 << 8) | 1;
                *((statbuf_ptr + 56) as *mut u32) = 1024;
            }
            0
        }
        Some(FdKind::File(fid)) => write_file_stat(fid, statbuf_ptr),
        _ => (-errno::EBADF as u64),
    }
}

// ---------------------------------------------------------------------------
// Pipe helpers
// ---------------------------------------------------------------------------

fn pipe_read(task: &mut TaskStruct, idx: usize, buf_ptr: usize, count: usize) -> u64 {
    let pipe = match &mut task.pipes[idx] {
        Some(p) => p,
        None => return (-errno::EBADF as u64),
    };

    if pipe.byte_count == 0 {
        // No data available — return 0 (EOF if writer closed, or would-block)
        if pipe.writers == 0 {
            return 0; // EOF
        }
        return 0; // non-blocking empty
    }

    let n = count.min(pipe.byte_count);
    let pipe_buf_size = 4096;

    for i in 0..n {
        let b = pipe.buf[pipe.read_pos];
        pipe.read_pos = (pipe.read_pos + 1) % pipe_buf_size;
        pipe.byte_count -= 1;
        unsafe {
            *((buf_ptr as *mut u8).add(i)) = b;
        }
    }

    n as u64
}

fn pipe_write(task: &mut TaskStruct, idx: usize, buf_ptr: usize, count: usize) -> u64 {
    let pipe = match &mut task.pipes[idx] {
        Some(p) => p,
        None => return (-errno::EBADF as u64),
    };

    if pipe.readers == 0 {
        // SIGPIPE would normally be delivered; return -EPIPE
        return (-crate::errno::EPIPE as u64);
    }

    let pipe_buf_size = 4096;
    let free = pipe_buf_size - pipe.byte_count;
    let n = count.min(free);

    for i in 0..n {
        let b = unsafe { *((buf_ptr as *const u8).add(i)) };
        pipe.buf[pipe.write_pos] = b;
        pipe.write_pos = (pipe.write_pos + 1) % pipe_buf_size;
        pipe.byte_count += 1;
    }

    n as u64
}

/// fcntl(fd, cmd, arg) — syscall 25
pub fn sys_fcntl(task: &mut TaskStruct, fd: usize, cmd: usize, arg: usize) -> u64 {
    match cmd {
        0 => {
            if task.fd_table.get(fd).is_some() {
                for newfd in arg..256 {
                    if task.fd_table.get(newfd).is_none() {
                        if let Some(fid) = task.fd_table.get_fid(fd) {
                            task.fd_table.alloc_file(fid, 0);
                        } else {
                            task.fd_table.alloc_kind(FdKind::Console, 0);
                        }
                        return newfd as u64;
                    }
                }
                (-errno::EMFILE as u64)
            } else {
                (-errno::EBADF as u64)
            }
        }
        1 => 0,
        2 => 0,
        3 => {
            if task.fd_table.get(fd).is_some() { 0 } else { (-errno::EBADF as u64) }
        }
        4 => 0,
        _ => (-errno::EINVAL as u64),
    }
}

/// pipe2(fds_ptr, flags) — syscall 59
///
/// Creates an anonymous pipe.  Writes fds[0] (read end) and fds[1] (write end)
/// into the user-space array at `fds_ptr`.
pub fn sys_pipe2(task: &mut TaskStruct, fds_ptr: usize, _flags: usize) -> u64 {
    // Find a free pipe slot
    let pipe_idx = match task.pipes.iter().position(|p| p.is_none()) {
        Some(i) => i,
        None => return (-crate::errno::EMFILE as u64),
    };

    // Create pipe
    task.pipes[pipe_idx] = Some(crate::task::Pipe {
        buf: [0u8; 4096],
        read_pos: 0,
        write_pos: 0,
        byte_count: 0,
        readers: 1,
        writers: 1,
    });

    // Allocate read fd
    let read_fd = match task.fd_table.alloc_kind(FdKind::PipeRead(pipe_idx), 0) {
        Some(fd) => fd,
        None => {
            task.pipes[pipe_idx] = None;
            return (-crate::errno::EMFILE as u64);
        }
    };

    // Allocate write fd
    let write_fd = match task.fd_table.alloc_kind(FdKind::PipeWrite(pipe_idx), 0) {
        Some(fd) => fd,
        None => {
            task.fd_table.close(read_fd);
            task.pipes[pipe_idx] = None;
            return (-crate::errno::EMFILE as u64);
        }
    };

    // Write fds to user-space
    unsafe {
        core::ptr::write_volatile(fds_ptr as *mut i32, read_fd as i32);
        core::ptr::write_volatile((fds_ptr as *mut i32).add(1), write_fd as i32);
    }

    0
}
