//! File System server — user-space IPC server that handles all filesystem
//! requests.  Single-threaded event loop + worker thread pool for block I/O.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use spin::RwLock;

use super::dentry::{Dentry, DentryFlags};
#[cfg(target_arch = "riscv64")]
use super::ext4::{fs::Ext4FileSystem, inode::load_inode};
use super::file::{FdTable, File};
use super::inode::InodeOp;
use super::mount::ExternalMount;
#[cfg(target_arch = "riscv64")]
use super::mount::VirtualDevDirectory;
use super::types::{Errno, Kstat, OpenFlags, SeekWhence};

use crate::print_uart;
use crate::kernel::ipc::channel::{ChannelId, with_channel, SendMatch, RecvMatch};
use crate::kernel::ipc::message::{Message, ShortPayload};
use crate::kernel::ipc::{deliver, wake, get_ipc_buffer};
use crate::kernel::sche::{self, block_current, IpcState};

// ---------------------------------------------------------------------------
// FS IPC protocol constants (Phase 0)
// ---------------------------------------------------------------------------

/// Well-known channel ID for filesystem requests.
pub const FS_CHANNEL: u32 = 1;

// Operation codes
const OP_OPEN:     u8 = 1;
const OP_READ:     u8 = 2;
const OP_CLOSE:    u8 = 3;
const OP_FSTAT:    u8 = 4;
const OP_LSEEK:    u8 = 5;
const OP_WRITE:    u8 = 6;
const OP_GETDENTS: u8 = 7;
const OP_READLINK: u8 = 8;
const OP_CREATE:   u8 = 9;
const OP_UNLINK:   u8 = 10;
const OP_RENAME:   u8 = 11;
const OP_PREAD:    u8 = 12;
const OP_OPEN_NOFOLLOW: u8 = 13;
const OP_RESOLVED_PATH: u8 = 14;

// ---------------------------------------------------------------------------
// Kernel-internal IPC helpers
// ---------------------------------------------------------------------------

/// Receive raw bytes from `channel_id`, blocking if necessary.
fn kernel_recv(channel_id: ChannelId) -> Vec<u8> {
    let tid = sche::current_thread();

    let action = with_channel(channel_id, |inner| inner.match_receiver(tid))
        .expect("kernel_recv: channel not found");

    match action {
        RecvMatch::Matched(sender_entry) => {
            let msg = sender_entry.msg.unwrap_or_else(|| {
                Message::new_short(0, ShortPayload { words: [0; 32], len: 0 })
            });
            let sender_tid = sender_entry.thread_id;
            let _ = deliver(&msg, tid, None, None);
            wake(sender_tid);

            if let Message::Short(_, ref payload) = msg {
                let n = payload.len.min(256) as usize;
                let mut buf = vec![0u8; n];
                for i in 0..((n + 7) / 8) {
                    let bytes = payload.words[i].to_le_bytes();
                    let off = i * 8;
                    let m = (n - off).min(8);
                    buf[off..off + m].copy_from_slice(&bytes[..m]);
                }
                buf
            } else {
                vec![]
            }
        }
        RecvMatch::Parked => {
            unsafe { block_current(IpcState::BlockedOnReceive(channel_id)); }
            let ipc_buf = get_ipc_buffer(tid).expect("kernel_recv: no buffer");
            if let Some(payload) = ipc_buf.read_short() {
                let n = payload.len.min(256) as usize;
                let mut buf = vec![0u8; n];
                for i in 0..((n + 7) / 8) {
                    let bytes = payload.words[i].to_le_bytes();
                    let off = i * 8;
                    let m = (n - off).min(8);
                    buf[off..off + m].copy_from_slice(&bytes[..m]);
                }
                buf
            } else {
                vec![]
            }
        }
    }
}

/// Send raw bytes through `channel_id`.  Blocks if no receiver is waiting.
fn kernel_send(channel_id: ChannelId, data: &[u8]) {
    let tid = sche::current_thread();
    let n = data.len().min(256);

    let mut words = [0usize; 32];
    let mut buf = [0u8; 256];
    buf[..n].copy_from_slice(&data[..n]);
    for i in 0..((n + 7) / 8) {
        let off = i * 8;
        let end = (off + 8).min(n);
        let mut w: usize = 0;
        for j in off..end {
            w |= (buf[j] as usize) << ((j - off) * 8);
        }
        words[i] = w;
    }
    let payload = ShortPayload { words, len: n as u16 };
    let msg = Message::new_short(1, payload);

    let action = with_channel(channel_id, |inner| inner.match_sender(tid, &msg))
        .expect("kernel_send: channel not found");

    match action {
        SendMatch::Matched(receiver_tid) => {
            let _ = deliver(&msg, receiver_tid, None, None);
            wake(receiver_tid);
        }
        SendMatch::Parked => {
            unsafe { block_current(IpcState::BlockedOnSend(channel_id)); }
        }
    }
}

// ---------------------------------------------------------------------------
// FsServer
// ---------------------------------------------------------------------------

pub struct FsServer {
    /// Global root dentry.
    pub root: Arc<Dentry>,
    external: Option<ExternalMount>,
    /// Per-process file descriptor tables.
    pub fd_tables: RwLock<BTreeMap<u32, FdTable>>,
}

impl FsServer {
    pub fn new(root_inode: Arc<dyn InodeOp>) -> Self {
        let root = Dentry::new("/".into(), None, DentryFlags::DIRECTORY, Some(root_inode));
        // print_uart("[fs] root dentry created, inode=");
        // print_uart(if root.inode.read().is_some() { "Y" } else { "N" });
        // print_uart(" neg=");
        // print_uart(if root.is_negative() { "Y" } else { "N" });
        // print_uart("\n");
        Self {
            root,
            external: None,
            fd_tables: RwLock::new(BTreeMap::new()),
        }
    }

    /// Attach a second ext4 volume to the boot namespace.
    #[cfg(target_arch = "riscv64")]
    pub(crate) fn mount_external_disk(&mut self, filesystem: Arc<Ext4FileSystem>) -> Result<(), Errno> {
        if self.external.is_some() {
            return Err(Errno::EBUSY);
        }
        let (existing_dev, _) = Self::path_walk(&self.root, "/dev")?;
        let virtual_dev = existing_dev.is_negative();
        let dev_dir = if virtual_dev {
            Dentry::new(
                "/dev".into(), Some(self.root.clone()), DentryFlags::DIRECTORY,
                Some(Arc::new(VirtualDevDirectory)),
            )
        } else if existing_dev.is_dir() {
            existing_dev
        } else {
            return Err(Errno::ENOTDIR);
        };

        let (existing, _) = Self::walk_from(&self.root, &dev_dir, "sdb", false)?;
        let virtual_disk_entry = existing.is_negative();
        if !virtual_disk_entry && !existing.is_dir() {
            return Err(Errno::ENOTDIR);
        }

        let inode = load_inode(2, filesystem.block_device.clone(), filesystem.clone());
        if !inode.is_dir() {
            return Err(Errno::EINVAL);
        }
        let mut flags = DentryFlags::DIRECTORY;
        flags.insert(DentryFlags::MOUNT_POINT);
        let root = Dentry::new("/dev/sdb".into(), Some(dev_dir.clone()), flags, Some(inode));

        dev_dir.children.write().insert("sdb".into(), Arc::downgrade(&root));
        if virtual_dev {
            self.root.children.write().insert("dev".into(), Arc::downgrade(&dev_dir));
        }
        self.external = Some(ExternalMount { _filesystem: filesystem, dev_dir, root, virtual_dev, virtual_disk_entry });
        Ok(())
    }

    /// Resolve a path through the dentry tree, keeping the final symlink.
    pub fn path_walk(root: &Arc<Dentry>, path: &str) -> Result<(Arc<Dentry>, Arc<Dentry>), Errno> {
        Self::walk_from(root, root, path, false)
    }

    fn walk_from(
        root: &Arc<Dentry>,
        start: &Arc<Dentry>,
        path: &str,
        follow_final: bool,
    ) -> Result<(Arc<Dentry>, Arc<Dentry>), Errno> {
        let mut current = start.clone();
        let mut path = Cow::Borrowed(path);
        let mut cursor = 0;
        let mut links = 0;
        loop {
            let remaining = path[cursor..].trim_start_matches('/');
            if remaining.is_empty() {
                break;
            }
            if current.is_negative() {
                return Err(Errno::ENOENT);
            }
            if !current.is_dir() {
                return Err(Errno::ENOTDIR);
            }
            let length = remaining.find('/').unwrap_or(remaining.len());
            let (name, rest) = remaining.split_at(length);
            cursor = path.len() - rest.len();
            match name {
                "." => continue,
                ".." => {
                    current = current.get_parent().unwrap_or_else(|| root.clone());
                    continue;
                }
                _ => {}
            }
            let child = if let Some(child) = current.lookup_child(name) {
                child
            } else {
                let inode = current.inode.read().clone().ok_or(Errno::ENOENT)?;
                let child = inode.lookup(name, current.clone());
                current.insert_child(name.into(), child)
            };
            if (follow_final || !rest.is_empty()) && child.flags.read().contains(DentryFlags::SYMLINK) {
                links += 1;
                if links > 40 {
                    return Err(Errno::ELOOP);
                }
                let inode = child.inode.read().clone().ok_or(Errno::ENOENT)?;
                let mut target = inode.read_link()?;
                if target.is_empty() {
                    return Err(Errno::ENOENT);
                }
                if target.len() + rest.len() > 4096 {
                    return Err(Errno::ENAMETOOLONG);
                }
                if target.starts_with('/') {
                    current = root.clone();
                }
                target.push_str(rest);
                path = Cow::Owned(target);
                cursor = 0;
            } else {
                current = child;
            }
        }
        let parent = current.get_parent().unwrap_or_else(|| current.clone());
        Ok((current, parent))
    }

    fn is_external(&self, dentry: &Arc<Dentry>) -> bool {
        self.external.as_ref().is_some_and(|disk| disk.contains(dentry))
    }

    fn is_virtual_dev(&self, dentry: &Arc<Dentry>) -> bool {
        self.external.as_ref().is_some_and(|disk| disk.virtual_dev && Arc::ptr_eq(&disk.dev_dir, dentry))
    }

    fn check_mount_mutation(&self, dentry: &Arc<Dentry>, parent: &Arc<Dentry>) -> Result<(), Errno> {
        if dentry.flags.read().contains(DentryFlags::MOUNT_POINT)
            || self.external.as_ref().is_some_and(|disk| Arc::ptr_eq(&disk.dev_dir, dentry))
        {
            return Err(Errno::EBUSY);
        }
        if self.is_virtual_dev(parent) {
            return Err(Errno::EROFS);
        }
        Ok(())
    }

    /// Open a file for a process, returning the fd.
    pub fn open(
        &self,
        pid: u32,
        path: &str,
        flags: OpenFlags,
        _mode: u16,
    ) -> Result<usize, Errno> {
        self.open_path(pid, path, flags, true)
    }

    fn open_path(&self, pid: u32, path: &str, flags: OpenFlags, follow_final: bool) -> Result<usize, Errno> {
        let (dentry, parent) = Self::walk_from(&self.root, &self.root, path, follow_final)?;
        if dentry.is_negative() && !flags.contains(OpenFlags::O_CREAT) {
            return Err(Errno::ENOENT);
        }
        if dentry.is_negative() {
            self.check_mount_mutation(&dentry, &parent)?;
        }
        let file = Arc::new(File::new(dentry, flags));
        let mut tables = self.fd_tables.write();
        let table = tables.entry(pid).or_insert_with(FdTable::new);
        table.alloc_fd(file).ok_or(Errno::ENOMEM)
    }

    /// Read symlink target. Does NOT follow the last component.
    pub fn readlink(&self, path: &str) -> Result<String, Errno> {
        let (target, _) = Self::path_walk(&self.root, path)?;
        let inode_opt = target.inode.read();
        match *inode_opt {
            Some(ref inode) => inode.read_link(),
            None => Err(Errno::ENOENT),
        }
    }

    /// Read from a file descriptor.
    pub fn read(&self, pid: u32, fd: usize, count: usize) -> Result<Vec<u8>, Errno> {
        let tables = self.fd_tables.read();
        let table = tables.get(&pid).ok_or(Errno::EBADF)?;
        let file = table.get_file(fd).ok_or(Errno::EBADF)?;
        let mut buf = vec![0u8; count];
        let n = file.read(&mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Read into a caller-provided buffer — no allocation.
    pub fn read_to(&self, pid: u32, fd: usize, buf: &mut [u8]) -> Result<usize, Errno> {
        let tables = self.fd_tables.read();
        let table = tables.get(&pid).ok_or(Errno::EBADF)?;
        let file = table.get_file(fd).ok_or(Errno::EBADF)?;
        Ok(file.read(buf)?)
    }

    /// Write to a file descriptor.
    pub fn write(&self, pid: u32, fd: usize, data: &[u8]) -> Result<usize, Errno> {
        let tables = self.fd_tables.read();
        let table = tables.get(&pid).ok_or(Errno::EBADF)?;
        let file = table.get_file(fd).ok_or(Errno::EBADF)?;
        Ok(file.write(data)?)
    }

    /// Close a file descriptor.
    pub fn close(&self, pid: u32, fd: usize) -> Result<(), Errno> {
        let mut tables = self.fd_tables.write();
        let table = tables.get_mut(&pid).ok_or(Errno::EBADF)?;
        if table.close(fd) {
            Ok(())
        } else {
            Err(Errno::EBADF)
        }
    }

    /// Seek within a file.
    pub fn lseek(&self, pid: u32, fd: usize, offset: isize, whence: SeekWhence) -> Result<usize, Errno> {
        let tables = self.fd_tables.read();
        let table = tables.get(&pid).ok_or(Errno::EBADF)?;
        let file = table.get_file(fd).ok_or(Errno::EBADF)?;
        let new_pos = file.seek(offset, whence)?;
        Ok(new_pos)
    }

    fn stat_dentry(&self, dentry: &Arc<Dentry>) -> Result<Kstat, Errno> {
        let inode = dentry.inode.read().clone().ok_or(Errno::ENOENT)?;
        let mut stat = inode.get_stat();
        stat.dev = u64::from(self.is_external(dentry));
        Ok(stat)
    }

    /// Get file metadata by path.
    pub fn stat(&self, _pid: u32, path: &str) -> Result<Kstat, Errno> {
        let (dentry, _) = Self::walk_from(&self.root, &self.root, path, true)?;
        self.stat_dentry(&dentry)
    }

    /// Get file metadata by fd.
    pub fn fstat(&self, pid: u32, fd: usize) -> Result<Kstat, Errno> {
        let tables = self.fd_tables.read();
        let table = tables.get(&pid).ok_or(Errno::EBADF)?;
        let file = table.get_file(fd).ok_or(Errno::EBADF)?;
        self.stat_dentry(&file.dentry).map_err(|_| Errno::EBADF)
    }

    /// Read directory entries.
    pub fn getdents(&self, pid: u32, fd: usize, count: usize) -> Result<Vec<u8>, Errno> {
        let tables = self.fd_tables.read();
        let table = tables.get(&pid).ok_or(Errno::EBADF)?;
        let file = table.get_file(fd).ok_or(Errno::EBADF)?;
        if file.dentry.flags.read().contains(DentryFlags::DIRECTORY) {
            let mut buf = vec![0u8; count];
            let n = match &self.external {
                Some(disk) => disk.getdents(&self.root, file, &mut buf),
                None => file.getdents(&mut buf).1,
            };
            buf.truncate(n);
            Ok(buf)
        } else {
            Err(Errno::ENOTDIR)
        }
    }

    /// Create a new file.
    pub fn create(&self, _pid: u32, path: &str, mode: u16) -> Result<(), Errno> {
        let (dentry, parent_dentry) = Self::path_walk(&self.root, path)?;
        self.check_mount_mutation(&dentry, &parent_dentry)?;
        if !dentry.is_negative() {
            return Err(Errno::EEXIST);
        }
        let pinode_opt = parent_dentry.inode.read().clone();
        if let Some(ref inode) = pinode_opt {
            inode.create(dentry.clone(), mode);
            Ok(())
        } else {
            Err(Errno::ENOENT)
        }
    }

    /// Create a new directory.
    pub fn mkdir(&self, _pid: u32, path: &str, mode: u16) -> Result<(), Errno> {
        let (dentry, parent_dentry) = Self::path_walk(&self.root, path)?;
        self.check_mount_mutation(&dentry, &parent_dentry)?;
        if !dentry.is_negative() {
            return Err(Errno::EEXIST);
        }
        let pinode_opt = parent_dentry.inode.read().clone();
        if let Some(ref inode) = pinode_opt {
            inode.mkdir(dentry.clone(), mode);
            Ok(())
        } else {
            Err(Errno::ENOENT)
        }
    }

    /// Rename (move) a file or directory.
    pub fn rename(&self, old_path: &str, new_path: &str) -> Result<(), Errno> {
        let (src_dentry, src_parent) = Self::path_walk(&self.root, old_path)?;
        if src_dentry.is_negative() { return Err(Errno::ENOENT); }
        let (dst_dentry, dst_parent) = Self::path_walk(&self.root, new_path)?;
        self.check_mount_mutation(&src_dentry, &src_parent)?;
        self.check_mount_mutation(&dst_dentry, &dst_parent)?;
        if self.is_external(&src_parent) != self.is_external(&dst_parent) {
            return Err(Errno::EXDEV);
        }
        let dst_pinode = dst_parent.inode.read().clone();
        if let Some(ref pinode) = dst_pinode {
            // Remove old name from source parent
            let src_pinode = src_parent.inode.read().clone();
            if let Some(ref pinode) = src_pinode {
                pinode.unlink(src_dentry.clone())?;
            }
            // Create new name under destination parent
            pinode.create(dst_dentry.clone(), 0o644);
            Ok(())
        } else {
            Err(Errno::ENOENT)
        }
    }

    /// Remove a file (unlink).
    pub fn unlink(&self, path: &str) -> Result<(), Errno> {
        let (dentry, parent_dentry) = Self::path_walk(&self.root, path)?;
        self.check_mount_mutation(&dentry, &parent_dentry)?;
        if dentry.is_negative() { return Err(Errno::ENOENT); }
        let pinode = parent_dentry.inode.read().clone();
        if let Some(ref inode) = pinode {
            inode.unlink(dentry).map(|_| ())
        } else {
            Err(Errno::ENOENT)
        }
    }

    // -----------------------------------------------------------------------
    // IPC event loop
    // -----------------------------------------------------------------------

    /// Dispatch a single request and return the response bytes.
    fn dispatch(&self, req: &[u8]) -> Vec<u8> {
        if req.is_empty() { return vec![0, 0, 0, 0, 0, 0, 0, 0]; }

        let op = req[0];
        let mut resp = vec![0u8; 256];

        match op {
            OP_OPEN | OP_OPEN_NOFOLLOW => {
                // req: [op:u8][flags:u8][path:...]
                let flags_byte = *req.get(1).unwrap_or(&0);
                let path_bytes = &req[2..];
                let path_len = path_bytes.iter().position(|&b| b == 0).unwrap_or(path_bytes.len());
                let path = core::str::from_utf8(&path_bytes[..path_len]).unwrap_or("/");
                let oflags = OpenFlags::from_raw(flags_byte as u32);

                match self.open_path(0, path, oflags, op != OP_OPEN_NOFOLLOW) {
                    Ok(fd) => {
                        resp[0..8].copy_from_slice(&0i64.to_le_bytes());
                        resp[8..16].copy_from_slice(&(fd as u64).to_le_bytes());
                    }
                    Err(e) => {
                        resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes());
                    }
                }
            }
            OP_READ | OP_PREAD => {
                // [op][fd:u64][count:u64][offset:u64 for OP_PREAD]
                let required = if op == OP_PREAD { 25 } else { 17 };
                if req.len() < required {
                    resp[..8].copy_from_slice(&(-(Errno::EINVAL as i64)).to_le_bytes());
                    return resp;
                }
                let fd = u64::from_le_bytes(req[1..9].try_into().unwrap()) as usize;
                let count = u64::from_le_bytes(req[9..17].try_into().unwrap()) as usize;
                let tables = self.fd_tables.read();
                let result = tables.get(&0).and_then(|table| table.get_file(fd)).ok_or(Errno::EBADF)
                    .and_then(|file| {
                        let end = 16 + count.min(resp.len() - 16);
                        let buffer = &mut resp[16..end];
                        if op == OP_PREAD {
                            let offset = u64::from_le_bytes(req[17..25].try_into().unwrap()) as usize;
                            file.read_at(offset, buffer)
                        } else {
                            file.read(buffer)
                        }
                    });
                match result {
                    Ok(n) => resp[8..16].copy_from_slice(&(n as u64).to_le_bytes()),
                    Err(e) => resp[..8].copy_from_slice(&(-(e as i64)).to_le_bytes()),
                }
            }
            OP_RESOLVED_PATH => {
                // [op][fd:u64][offset:u64]
                if req.len() < 17 {
                    resp[..8].copy_from_slice(&(-(Errno::EINVAL as i64)).to_le_bytes());
                    return resp;
                }
                let fd = u64::from_le_bytes(req[1..9].try_into().unwrap()) as usize;
                let offset = u64::from_le_bytes(req[9..17].try_into().unwrap()) as usize;
                let tables = self.fd_tables.read();
                if let Some(file) = tables.get(&0).and_then(|table| table.get_file(fd)) {
                    let path = file.dentry.absolute_path.trim_start_matches('/');
                    let bytes = core::iter::once(b'/').chain(path.bytes()).skip(offset);
                    let mut written = 0;
                    for (slot, byte) in resp[16..].iter_mut().zip(bytes) {
                        *slot = byte;
                        written += 1;
                    }
                    resp[8..16].copy_from_slice(&(written as u64).to_le_bytes());
                } else {
                    resp[..8].copy_from_slice(&(-(Errno::EBADF as i64)).to_le_bytes());
                }
            }
            OP_CLOSE => {
                // req: [op:u8][fd:u64 LE]
                let fd = u64::from_le_bytes(req.get(1..9).map(|s| s.try_into().unwrap()).unwrap_or([0; 8])) as usize;
                match self.close(0, fd) {
                    Ok(()) => resp[0..8].copy_from_slice(&0i64.to_le_bytes()),
                    Err(e) => resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes()),
                }
            }
            OP_FSTAT => {
                // req: [op:u8][fd:u64 LE]
                let fd = u64::from_le_bytes(req.get(1..9).map(|s| s.try_into().unwrap()).unwrap_or([0; 8])) as usize;
                match self.fstat(0, fd) {
                    Ok(stat) => {
                        resp[0..8].copy_from_slice(&0i64.to_le_bytes());
                        resp[8..16].copy_from_slice(&stat.size.to_le_bytes());
                        resp[16..24].copy_from_slice(&stat.ino.to_le_bytes());
                        resp[24..28].copy_from_slice(&u32::from(stat.mode).to_le_bytes());
                        resp[28..32].copy_from_slice(&stat.nlink.to_le_bytes());
                        resp[32..36].copy_from_slice(&stat.blksize.to_le_bytes());
                        resp[36..44].copy_from_slice(&stat.dev.to_le_bytes());
                    }
                    Err(e) => {
                        resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes());
                    }
                }
            }
            OP_LSEEK => {
                // req: [op:u8][fd:u64 LE][offset:i64 LE][whence:u8]
                let fd = u64::from_le_bytes(req.get(1..9).map(|s| s.try_into().unwrap()).unwrap_or([0; 8])) as usize;
                let offset = i64::from_le_bytes(req.get(9..17).map(|s| s.try_into().unwrap()).unwrap_or([0; 8])) as isize;
                let whence_byte = *req.get(17).unwrap_or(&0);
                let whence = match whence_byte {
                    0 => SeekWhence::Set,
                    1 => SeekWhence::Cur,
                    2 => SeekWhence::End,
                    _ => SeekWhence::Set,
                };
                match self.lseek(0, fd, offset, whence) {
                    Ok(pos) => {
                        resp[0..8].copy_from_slice(&0i64.to_le_bytes());
                        resp[8..16].copy_from_slice(&(pos as u64).to_le_bytes());
                    }
                    Err(e) => {
                        resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes());
                    }
                }
            }
            OP_WRITE => {
                // 新协议：[op:1][fd:8][len:2][data...]
                let fd = u64::from_le_bytes(
                    req.get(1..9).map(|s| s.try_into().unwrap()).unwrap_or([0; 8])
                ) as usize;
                let len = u16::from_le_bytes(
                    req.get(9..11).map(|s| s.try_into().unwrap()).unwrap_or([0; 2])
                ) as usize;
                let data = req.get(11..).unwrap_or(&[]);
                let n = data.len().min(len);            // 用 len 截掉 padding
                match self.write(0, fd, &data[..n]) {
                    Ok(written) => {
                        resp[0..8].copy_from_slice(&0i64.to_le_bytes());
                        resp[8..16].copy_from_slice(&(written as u64).to_le_bytes());
                    }
                    Err(e) => {
                        resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes());
                    }
                }
            }
            OP_GETDENTS => {
                // req: [op:u8][fd:u64 LE][count:u64 LE]
                let fd = u64::from_le_bytes(req.get(1..9).map(|s| s.try_into().unwrap()).unwrap_or([0; 8])) as usize;
                let count = u64::from_le_bytes(req.get(9..17).map(|s| s.try_into().unwrap()).unwrap_or([0; 8])) as usize;

                match self.getdents(0, fd, count.min(240)) {
                    Ok(entries) => {
                        resp[0..8].copy_from_slice(&0i64.to_le_bytes());
                        resp[8..16].copy_from_slice(&(entries.len() as u64).to_le_bytes());
                        let copy = entries.len().min(resp.len() - 16);
                        resp[16..16 + copy].copy_from_slice(&entries[..copy]);
                    }
                    Err(e) => {
                        resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes());
                    }
                }
            }
            OP_READLINK => {
                // req: [op:u8][path:...]
                let path_bytes = &req[1..];
                let path_len = path_bytes.iter().position(|&b| b == 0).unwrap_or(path_bytes.len());
                let path = core::str::from_utf8(&path_bytes[..path_len]).unwrap_or("/");

                match self.readlink(path) {
                    Ok(target) => {
                        resp[0..8].copy_from_slice(&0i64.to_le_bytes());
                        let t = target.as_bytes();
                        let copy = t.len().min(resp.len() - 8);
                        resp[8..16].copy_from_slice(&(copy as u64).to_le_bytes());
                        resp[16..16 + copy].copy_from_slice(&t[..copy]);
                    }
                    Err(e) => {
                        resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes());
                    }
                }
            }
            OP_CREATE => {
                // req: [op:u8][mode:u16 LE][path:...]
                let mode = u16::from_le_bytes([req.get(1).copied().unwrap_or(0),
                                               req.get(2).copied().unwrap_or(0)]);
                let path_bytes = &req[3..];
                let path_len = path_bytes.iter().position(|&b| b == 0).unwrap_or(path_bytes.len());
                let path = core::str::from_utf8(&path_bytes[..path_len]).unwrap_or("");
                match self.create(0, path, mode) {
                    Ok(()) => { /* default zero-filled resp = success */ }
                    Err(e) => { resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes()); }
                }
            }
            OP_UNLINK => {
                // req: [op:u8][path:...]
                let path_bytes = &req[1..];
                let path_len = path_bytes.iter().position(|&b| b == 0).unwrap_or(path_bytes.len());
                let path = core::str::from_utf8(&path_bytes[..path_len]).unwrap_or("");
                match self.unlink(path) {
                    Ok(()) => { /* success */ }
                    Err(e) => { resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes()); }
                }
            }
            OP_RENAME => {
                // req: [op:u8][old_len:u8][old_path][new_path]
                let old_len = *req.get(1).unwrap_or(&0) as usize;
                let path_bytes = &req[2..];
                let old_path = core::str::from_utf8(
                    &path_bytes[..old_len.min(path_bytes.len())]).unwrap_or("");
                let _new_start = 2 + old_len;
                let new_path = core::str::from_utf8(
                    &path_bytes[old_len..]).unwrap_or("");
                // trim nulls
                let new_path = new_path.trim_end_matches('\0');
                match self.rename(old_path, new_path) {
                    Ok(()) => { /* success */ }
                    Err(e) => { resp[0..8].copy_from_slice(&(-(e as i64)).to_le_bytes()); }
                }
            }
            _ => {
                resp[0..8].copy_from_slice(&(-(Errno::ENOSYS as i64)).to_le_bytes());
            }
        }

        resp
    }

    /// Run the IPC event loop on the well-known FS channel.
    ///
    /// This function never returns — it services filesystem requests
    /// in a loop.  Create a dedicated kernel thread for it.
    pub fn run_ipc_loop(self: Arc<Self>) -> ! {
        // create_channel allocates sequential IDs starting at 0.
        // Call it twice so the FS channel gets ID 1 (FS_CHANNEL).
        let _ = crate::kernel::ipc::channel::create_channel(0); // ChannelId(0)
        let fs_channel = crate::kernel::ipc::channel::create_channel(0).unwrap(); // ChannelId(1)
        debug_assert!(fs_channel.0 == FS_CHANNEL);

        loop {
            let request = kernel_recv(fs_channel);
            let response = self.dispatch(&request);
            kernel_send(fs_channel, &response);
        }
    }
}
