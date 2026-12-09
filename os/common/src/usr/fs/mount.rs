//! External ext4 mount and the virtual directory used when /dev is absent.

use alloc::sync::Arc;
#[cfg(target_arch = "riscv64")]
use core::any::Any;

use super::dentry::Dentry;
use super::ext4::block_op::LinuxDirent64;
use super::ext4::fs::Ext4FileSystem;
use super::file::File;
#[cfg(target_arch = "riscv64")]
use super::inode::InodeOp;
#[cfg(target_arch = "riscv64")]
use super::types::{Errno, FileType, Kstat, SyscallRet};

pub(super) struct ExternalMount {
    pub(super) dev_dir: Arc<Dentry>,
    pub(super) root: Arc<Dentry>,
    pub(super) virtual_dev: bool,
    pub(super) virtual_disk_entry: bool,
    // Kept alive until after the mount dentries release their inodes.
    pub(super) _filesystem: Arc<Ext4FileSystem>,
}

impl ExternalMount {
    pub(super) fn contains(&self, dentry: &Arc<Dentry>) -> bool {
        let mut current = Some(dentry.clone());
        while let Some(node) = current {
            if Arc::ptr_eq(&node, &self.root) {
                return true;
            }
            current = node.get_parent();
        }
        false
    }

    pub(super) fn getdents(&self, fs_root: &Arc<Dentry>, file: &File, buf: &mut [u8]) -> usize {
        let extra = if self.virtual_dev && Arc::ptr_eq(&file.dentry, fs_root) {
            Some(("dev", &self.dev_dir))
        } else if self.virtual_disk_entry && Arc::ptr_eq(&file.dentry, &self.dev_dir) {
            Some(("sdb", &self.root))
        } else {
            None
        };
        let Some((name, child)) = extra else { return file.getdents(buf).1; };
        let disk_end = file.dentry.inode.read().as_ref().map_or(0, |inode| inode.get_size());
        let pos = *file.pos.read();
        if pos < disk_end {
            let (next, written) = file.getdents(buf);
            if written != 0 || next < disk_end {
                return written;
            }
        } else if pos > disk_end {
            return 0;
        }

        // Append the virtual entry after the underlying directory reaches EOF.
        let record_len = (19 + name.len() + 1).next_multiple_of(8);
        if buf.len() < record_len {
            return 0;
        }
        let next = disk_end + record_len;
        let ino = child.inode.read().as_ref().map_or(0, |inode| inode.get_stat().ino);
        LinuxDirent64 {
            d_ino: ino,
            d_off: next as u64,
            d_reclen: record_len as u16,
            d_type: 4, // Linux DT_DIR
            d_name: name.as_bytes().to_vec(),
        }.write_to_mem(&mut buf[..record_len]);
        *file.pos.write() = next;
        record_len
    }
}

#[cfg(target_arch = "riscv64")]
pub(super) struct VirtualDevDirectory;

#[cfg(target_arch = "riscv64")]
impl InodeOp for VirtualDevDirectory {
    fn as_any(&self) -> &dyn Any { self }
    fn read(&self, _offset: usize, _buf: &mut [u8]) -> usize { 0 }
    fn write(&self, _offset: usize, _buf: &[u8]) -> usize { 0 }

    fn lookup(&self, name: &str, parent: Arc<Dentry>) -> Arc<Dentry> {
        Dentry::negative(alloc::format!("/dev/{name}"), Some(parent))
    }

    // FsServer rejects mutations of this virtual directory before dispatching.
    fn create(&self, _dentry: Arc<Dentry>, _mode: u16) {}
    fn mkdir(&self, _dentry: Arc<Dentry>, _mode: u16) {}
    fn symlink(&self, _dentry: Arc<Dentry>, _target: &str) {}
    fn mknod(&self, _dentry: Arc<Dentry>, _mode: u16, _rdev: u64) {}
    fn unlink(&self, _dentry: Arc<Dentry>) -> SyscallRet { Err(Errno::EROFS) }
    fn truncate(&self, _size: usize) -> SyscallRet { Err(Errno::EROFS) }
    fn fsync(&self) -> SyscallRet { Ok(0) }

    fn get_stat(&self) -> Kstat {
        Kstat { ino: u64::MAX, mode: 0o40555, file_type: FileType::Dir, ..Kstat::default() }
    }

    fn get_size(&self) -> usize { 0 }
    fn getdents(&self, offset: usize, _buf: &mut [u8]) -> (usize, usize) { (offset, 0) }
}
