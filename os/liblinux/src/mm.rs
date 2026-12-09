//! Linux memory management syscall implementations.

use crate::errno;
use crate::native;
use crate::task::TaskStruct;

/// brk(new_brk) — syscall 214
///
/// Sets the program break. If new_brk is 0, returns the current brk.
pub fn sys_brk(task: &mut TaskStruct, new_brk: usize) -> u64 {
    if new_brk == 0 {
        return task.brk as u64;
    }
    match task.do_brk(new_brk) {
        Ok(brk) => brk as u64,
        Err(e) => (-e as u64),
    }
}

/// mmap(addr, length, prot, flags, fd, offset) — syscall 222.
/// Private file mappings are populated eagerly over FsServer IPC.
pub fn sys_mmap(
    task: &mut TaskStruct, addr: usize, length: usize, prot: usize,
    flags: usize, fd: usize, offset: usize,
) -> u64 {
    match mmap(task, addr, length, prot, flags, fd, offset) {
        Ok(addr) => addr as u64,
        Err(err) => -err as u64,
    }
}

const PAGE_SIZE: usize = 4096;

fn mmap(
    task: &mut TaskStruct, addr: usize, length: usize, prot: usize,
    flags: usize, fd: usize, offset: usize,
) -> Result<usize, isize> {
    const MAP_PRIVATE: usize = 0x02;
    const MAP_FIXED: usize = 0x10;
    const MAP_ANONYMOUS: usize = 0x20;
    const MAP_FIXED_NOREPLACE: usize = 0x100000;

    let len = length.checked_next_multiple_of(PAGE_SIZE).ok_or(errno::EINVAL)?;
    let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
    let replace = flags & MAP_FIXED != 0 && flags & MAP_FIXED_NOREPLACE == 0;
    let start = if fixed { addr } else { task.mmap_base };
    let end = start.checked_add(len).ok_or(errno::EINVAL)?;
    if len == 0 || prot & !7 != 0 || start == 0 || start % PAGE_SIZE != 0 {
        return Err(errno::EINVAL);
    }
    let backing = if flags & MAP_ANONYMOUS == 0 {
        if flags & 0x0f != MAP_PRIVATE {
            return Err(errno::ENOSYS);
        }
        if offset % PAGE_SIZE != 0 || offset.checked_add(len).is_none_or(|end| end > isize::MAX as usize) {
            return Err(errno::EINVAL);
        }
        let fid = task.fd_table.get_fid(fd).ok_or(errno::EBADF)?;
        let stat = crate::ipc::fs_fstat(fid)?;
        if stat.mode & 0o170000 != 0o100000 {
            return Err(errno::ENODEV);
        }
        let bytes = (stat.size as usize).saturating_sub(offset).min(len);
        Some((fid, bytes))
    } else {
        None
    };
    let setup_prot = if backing.is_some() { 3 } else { prot };
    for va in (start..end).step_by(PAGE_SIZE) {
        let ret = unsafe { native::map_new_page(va, setup_prot, replace) };
        if ret < 0 {
            unmap_range(start, va);
            return Err(-ret);
        }
    }
    if let Some((fid, bytes)) = backing {
        let buf = unsafe { core::slice::from_raw_parts_mut(start as *mut u8, bytes) };
        let result = crate::ipc::fs_read_at(fid, buf, offset).and_then(|copied| {
            if copied != bytes {
                return Err(errno::EIO);
            }
            protect_range(start, end, prot)
        });
        if let Err(err) = result {
            unmap_range(start, end);
            return Err(err);
        }
    }
    if !fixed || (start <= task.mmap_base && task.mmap_base < end) {
        task.mmap_base = end;
    }
    Ok(start)
}

fn unmap_range(start: usize, end: usize) {
    for va in (start..end).step_by(PAGE_SIZE) {
        unsafe { native::unmap_page(va); }
    }
}

fn protect_range(start: usize, end: usize, prot: usize) -> Result<(), isize> {
    for va in (start..end).step_by(PAGE_SIZE) {
        let ret = unsafe { native::mprotect_page(va, prot) };
        if ret < 0 {
            return Err(-ret);
        }
    }
    Ok(())
}

/// munmap(addr, length) — syscall 215
pub fn sys_munmap(_task: &mut TaskStruct, addr: usize, len: usize) -> u64 {
    let Some(end) = addr.checked_add(len).and_then(|end| end.checked_next_multiple_of(PAGE_SIZE)) else {
        return -errno::EINVAL as u64;
    };
    if addr % PAGE_SIZE != 0 || len == 0 {
        return -errno::EINVAL as u64;
    }
    unmap_range(addr, end);
    0
}

/// mprotect(addr, len, prot) — syscall 226
pub fn sys_mprotect(_task: &mut TaskStruct, addr: usize, len: usize, prot: usize) -> u64 {
    let Some(end) = addr.checked_add(len).and_then(|end| end.checked_next_multiple_of(PAGE_SIZE)) else {
        return -errno::EINVAL as u64;
    };
    if addr % PAGE_SIZE != 0 || prot & !7 != 0 {
        return -errno::EINVAL as u64;
    }
    match protect_range(addr, end, prot) {
        Ok(()) => 0,
        Err(err) => -err as u64,
    }
}

/// madvise(addr, len, advice) — syscall 233
///
/// Give advice about use of memory — always succeeds (no-op).
pub fn sys_madvise(_task: &mut TaskStruct, _addr: usize, _len: usize, _advice: usize) -> u64 {
    0
}
