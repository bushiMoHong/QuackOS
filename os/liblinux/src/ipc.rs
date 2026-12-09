//! IPC wrapper layer — communicates with FsServer, ProcServer, etc.
//! over microkernel IPC channels via SVC #1 native syscalls.

use crate::native;

/// Well-known channel for the filesystem server (Phase 1).
const FS_CHANNEL: u32 = 1;

/// Maximum IPC message payload size (ShortPayload = 256 bytes).
const IPC_MAX: usize = 256;
pub(crate) const FS_OPEN_PATH_MAX: usize = IPC_MAX - 2;

// ---------------------------------------------------------------------------
// FS protocol constants (must match kernel's FsServer dispatch)
// ---------------------------------------------------------------------------
const OP_OPEN:     u8 = 1;
const OP_READ:     u8 = 2;
const OP_CLOSE:    u8 = 3;
const OP_FSTAT:    u8 = 4;
const OP_LSEEK:    u8 = 5;
const OP_WRITE:    u8 = 6;
const OP_GETDENTS: u8 = 7;
const OP_READLINK: u8 = 8;
const OP_PREAD:    u8 = 12;
const OP_OPEN_NOFOLLOW: u8 = 13;
const OP_RESOLVED_PATH: u8 = 14;

// ---------------------------------------------------------------------------
// FS operations
// ---------------------------------------------------------------------------

/// Open a file. Returns FsServer file identifier (fid) on success.
/// Errors are returned as positive errno values.
pub fn fs_open(path: &str) -> Result<u64, isize> {
    open_request(path, OP_OPEN)
}

pub fn fs_open_nofollow(path: &str) -> Result<u64, isize> {
    open_request(path, OP_OPEN_NOFOLLOW)
}

fn open_request(path: &str, op: u8) -> Result<u64, isize> {
    let mut req = [0u8; IPC_MAX];
    req[0] = op;
    req[1] = 0; // O_RDONLY
    let n = path.len().min(FS_OPEN_PATH_MAX);
    req[2..2 + n].copy_from_slice(&path.as_bytes()[..n]);

    let mut resp = [0u8; IPC_MAX];
    let ret = unsafe { native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, IPC_MAX,
                                         resp.as_mut_ptr() as usize, IPC_MAX) };
    if ret < 0 { return Err(-ret); }
    if resp[0..8] == [0, 0, 0, 0, 0, 0, 0, 0] {
        // Success — fid is at bytes 8-15
        Ok(u64::from_le_bytes(resp[8..16].try_into().unwrap()))
    } else {
        // FsServer sends a negative errno; normalize to positive.
        Err(-(i64::from_le_bytes(resp[0..8].try_into().unwrap()) as isize))
    }
}

/// Read from a file.
pub fn fs_read(fid: u64, buf: &mut [u8]) -> Result<usize, isize> {
    read_request(fid, buf, None)
}

/// Fill the buffer from a fixed file offset, leaving the descriptor cursor untouched.
pub fn fs_read_at(fid: u64, buf: &mut [u8], offset: usize) -> Result<usize, isize> {
    let mut total = 0;
    while total < buf.len() {
        let position = offset.checked_add(total).ok_or(crate::errno::EINVAL)?;
        match read_request(fid, &mut buf[total..], Some(position)) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(_) if total > 0 => break,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

fn read_request(fid: u64, buf: &mut [u8], offset: Option<usize>) -> Result<usize, isize> {
    let mut req = [0u8; 25];
    req[0] = OP_READ;
    req[1..9].copy_from_slice(&fid.to_le_bytes());
    req[9..17].copy_from_slice(&(buf.len() as u64).to_le_bytes());
    if let Some(offset) = offset {
        req[0] = OP_PREAD;
        req[17..25].copy_from_slice(&(offset as u64).to_le_bytes());
    }

    read_reply(&req, buf)
}

/// Retrieve the absolute path after mount and symlink resolution.
pub fn fs_resolved_path(fid: u64, out: &mut [u8]) -> Result<usize, isize> {
    let mut total = 0;
    let mut req = [0u8; 17];
    req[0] = OP_RESOLVED_PATH;
    req[1..9].copy_from_slice(&fid.to_le_bytes());
    loop {
        req[9..17].copy_from_slice(&(total as u64).to_le_bytes());
        // The last response can be longer than the caller has room for.
        let mut part = [0u8; IPC_MAX - 16];
        let count = read_reply(&req, &mut part)?;
        let end = total + count;
        if end > out.len() {
            return Err(crate::errno::ENAMETOOLONG);
        }
        out[total..end].copy_from_slice(&part[..count]);
        total = end;
        if count < part.len() {
            return Ok(total);
        }
    }
}

fn read_reply(req: &[u8], buf: &mut [u8]) -> Result<usize, isize> {
    let mut resp = [0u8; IPC_MAX];
    let ret = unsafe { native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, req.len(),
                                         resp.as_mut_ptr() as usize, IPC_MAX) };
    if ret < 0 { return Err(-ret); }
    let err = i64::from_le_bytes(resp[0..8].try_into().unwrap());
    if err < 0 { return Err(-err as isize); }

    let n = u64::from_le_bytes(resp[8..16].try_into().unwrap()) as usize;
    if n > buf.len().min(IPC_MAX - 16) { return Err(crate::errno::EIO); }
    buf[..n].copy_from_slice(&resp[16..16 + n]);
    Ok(n)
}

/// Write to a file.
pub fn fs_write(fid: u64, buf: &[u8]) -> Result<usize, isize> {
    // 新协议：[op:1][fd:8][len:2][data...]
    // 头部 11 字节，数据区 IPC_MAX - 11 = 245 字节
    const HDR: usize = 11;
    const MAX_CHUNK: usize = IPC_MAX - HDR;

    let mut total = 0usize;
    while total < buf.len() {
        let chunk = (buf.len() - total).min(MAX_CHUNK);

        let mut req = [0u8; IPC_MAX];
        req[0] = OP_WRITE;
        req[1..9].copy_from_slice(&fid.to_le_bytes());
        req[9..11].copy_from_slice(&(chunk as u16).to_le_bytes());
        req[HDR..HDR + chunk].copy_from_slice(&buf[total..total + chunk]);

        let mut resp = [0u8; IPC_MAX];
        let ret = unsafe {
            native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, IPC_MAX,
                             resp.as_mut_ptr() as usize, IPC_MAX)
        };
        // IPC 传输失败：已经写了一部分时按 POSIX 返回已写字节数
        if ret < 0 {
            return if total > 0 { Ok(total) } else { Err(-ret) };
        }
        let err = i64::from_le_bytes(resp[0..8].try_into().unwrap());
        if err < 0 {
            return if total > 0 { Ok(total) } else { Err(-err as isize) };
        }
        let written = u64::from_le_bytes(resp[8..16].try_into().unwrap()) as usize;
        if written == 0 {
            break; // 防死循环
        }
        total += written;
    }
    Ok(total)
}

/// Close a file.
pub fn fs_close(fid: u64) -> Result<(), isize> {
    let mut req = [0u8; IPC_MAX];
    req[0] = OP_CLOSE;
    req[1..9].copy_from_slice(&fid.to_le_bytes());

    let mut resp = [0u8; IPC_MAX];
    let ret = unsafe { native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, IPC_MAX,
                                         resp.as_mut_ptr() as usize, IPC_MAX) };
    if ret < 0 { return Err(-ret); }
    let err = i64::from_le_bytes(resp[0..8].try_into().unwrap());
    if err < 0 { return Err(-err as isize); }
    Ok(())
}

pub struct FileStat {
    pub dev: u64,
    pub size: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub blksize: u32,
}

/// Read the file size and metadata from the FsServer.
pub fn fs_fstat(fid: u64) -> Result<FileStat, isize> {
    let mut req = [0u8; IPC_MAX];
    req[0] = OP_FSTAT;
    req[1..9].copy_from_slice(&fid.to_le_bytes());

    let mut resp = [0u8; IPC_MAX];
    let ret = unsafe { native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, IPC_MAX,
                                         resp.as_mut_ptr() as usize, IPC_MAX) };
    if ret < 0 { return Err(-ret); }
    let err = i64::from_le_bytes(resp[0..8].try_into().unwrap());
    if err < 0 { return Err(-err as isize); }
    Ok(FileStat {
        dev: u64::from_le_bytes(resp[36..44].try_into().unwrap()),
        size: u64::from_le_bytes(resp[8..16].try_into().unwrap()),
        ino: u64::from_le_bytes(resp[16..24].try_into().unwrap()),
        mode: u32::from_le_bytes(resp[24..28].try_into().unwrap()),
        nlink: u32::from_le_bytes(resp[28..32].try_into().unwrap()),
        blksize: u32::from_le_bytes(resp[32..36].try_into().unwrap()),
    })
}

/// getdents64 — read directory entries.
pub fn fs_getdents(fid: u64, buf: &mut [u8]) -> Result<usize, isize> {
    let mut req = [0u8; IPC_MAX];
    req[0] = OP_GETDENTS;
    req[1..9].copy_from_slice(&fid.to_le_bytes());
    req[9..17].copy_from_slice(&(buf.len() as u64).to_le_bytes());

    let mut resp = [0u8; IPC_MAX];
    let ret = unsafe {
        native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, IPC_MAX,
                         resp.as_mut_ptr() as usize, IPC_MAX)
    };
    if ret < 0 { return Err(-ret); }
    let err = i64::from_le_bytes(resp[0..8].try_into().unwrap());
    if err < 0 { return Err(-err as isize); }
    let n = u64::from_le_bytes(resp[8..16].try_into().unwrap()) as usize;
    let copy = n.min(buf.len());
    buf[..copy].copy_from_slice(&resp[16..16 + copy]);
    Ok(n)
}

/// readlink — read symlink target path. Returns (target_bytes, actual_len).
pub fn fs_readlink(path: &str, buf: &mut [u8]) -> Result<usize, isize> {
    let mut req = [0u8; IPC_MAX];
    req[0] = OP_READLINK;
    let n = path.as_bytes().len().min(IPC_MAX - 1);
    req[1..1 + n].copy_from_slice(&path.as_bytes()[..n]);

    let mut resp = [0u8; IPC_MAX];
    let ret = unsafe {
        native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, IPC_MAX,
                         resp.as_mut_ptr() as usize, IPC_MAX)
    };
    if ret < 0 { return Err(-ret); }
    let err = i64::from_le_bytes(resp[0..8].try_into().unwrap());
    if err < 0 { return Err(-err as isize); }
    let len = u64::from_le_bytes(resp[8..16].try_into().unwrap()) as usize;
    let copy = len.min(buf.len());
    buf[..copy].copy_from_slice(&resp[16..16 + copy]);
    Ok(len)
}

/// Seek within a file.
pub fn fs_lseek(fid: u64, offset: isize, whence: u8) -> Result<usize, isize> {
    let mut req = [0u8; IPC_MAX];
    req[0] = OP_LSEEK;
    req[1..9].copy_from_slice(&fid.to_le_bytes());
    req[9..17].copy_from_slice(&(offset as i64).to_le_bytes());
    req[17] = whence;

    let mut resp = [0u8; IPC_MAX];
    let ret = unsafe { native::ipc_call(FS_CHANNEL, req.as_ptr() as usize, IPC_MAX,
                                         resp.as_mut_ptr() as usize, IPC_MAX) };
    if ret < 0 { return Err(-ret); }
    let err = i64::from_le_bytes(resp[0..8].try_into().unwrap());
    if err < 0 { return Err(-err as isize); }
    Ok(u64::from_le_bytes(resp[8..16].try_into().unwrap()) as usize)
}
