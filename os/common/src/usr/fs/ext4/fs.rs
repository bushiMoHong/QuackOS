use alloc::vec;
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::usr::fs::dev::block_dev::BlockDevice;
use super::block_group::{Ext4GroupDescDisk, GroupDesc};
use super::super_block::{Ext4SuperBlock, Ext4SuperBlockDisk};
use super::block_op::EXT4_BLOCK_SIZE;
use super::inode::{crc32c, read_block, write_block, Ext4InodeDisk};

// ---------------------------------------------------------------------------
// Ext4FileSystem
// ---------------------------------------------------------------------------

pub struct Ext4FileSystem {
    pub super_block: Arc<Ext4SuperBlock>,
    pub block_groups: Vec<Arc<GroupDesc>>,
    pub block_device: Arc<dyn BlockDevice>,
}

const EXT4_SUPERBLOCK_OFFSET: usize = 1024;

impl Ext4FileSystem {
    /// Opens and loads an Ext4 filesystem from the `block_device`.
    /// Returns the filesystem handle.
    pub fn open(block_device: Arc<dyn BlockDevice>) -> Arc<Self> {
        Self::try_open(block_device).expect("Failed to read ext4 filesystem")
    }

    /// Open a clean, whole-device ext4 filesystem and validate its metadata geometry.
    pub fn try_open(block_device: Arc<dyn BlockDevice>) -> Result<Arc<Self>, &'static str> {
        if block_device.size() < EXT4_BLOCK_SIZE {
            return Err("Device too small for ext4");
        }
        let data = read_block(&block_device, 0, EXT4_BLOCK_SIZE);
        let disk = unsafe {
            data.as_ptr().add(EXT4_SUPERBLOCK_OFFSET).cast::<Ext4SuperBlockDisk>().read_unaligned()
        };
        disk.validate_geometry(
            block_device.size(),
            core::mem::size_of::<Ext4GroupDescDisk>(),
            core::mem::size_of::<Ext4InodeDisk>(),
        )?;
        let super_block = Arc::new(Ext4SuperBlock::new(&disk));

        let block_size = super_block.block_size as usize;
        let gdt_block = (EXT4_SUPERBLOCK_OFFSET / block_size) + 1;
        let descs_per_block = block_size / core::mem::size_of::<Ext4GroupDescDisk>();
        let groups = super_block.block_group_count as usize;
        let mut block_groups = Vec::new();
        block_groups.try_reserve_exact(groups).map_err(|_| "Cannot allocate ext4 group table")?;
        for block in 0..groups.div_ceil(descs_per_block) {
            let remaining = groups - block_groups.len();
            let data = read_block(&block_device, gdt_block + block, block_size);
            for index in 0..remaining.min(descs_per_block) {
                let desc = unsafe { data.as_ptr().cast::<Ext4GroupDescDisk>().add(index).read_unaligned() };
                let group = GroupDesc::new(&desc, block_groups.len() as u32);
                let inode_table = group.inode_table();
                if inode_table == 0 || inode_table >= super_block.blocks_count {
                    return Err("Invalid ext4 inode table");
                }
                block_groups.push(Arc::new(group));
            }
        }

        Ok(Arc::new(Self { super_block, block_groups, block_device }))
    }

    pub fn alloc_inode(&self, block_device: Arc<dyn BlockDevice>, is_dir: bool) -> usize {
        let inode_bitmap_size = self.super_block.inodes_per_group as usize / 8;
        for (i, group) in self.block_groups.iter().enumerate() {
            if let Some(local_inode_num) = group.alloc_inode(
                block_device.clone(),
                self.block_size(),
                inode_bitmap_size,
                is_dir,
            ) {
                self.super_block.inner.write().free_inodes_count -= 1;
                let global_inode_num =
                    local_inode_num + self.super_block.inodes_per_group as usize * i + 1;
                self.write_group_desc(i);
                self.write_superblock();
                return global_inode_num;
            }
        }
        panic!("No available inode!");
    }

    pub fn dealloc_inode(
        &self,
        block_device: Arc<dyn BlockDevice>,
        global_inode_num: usize,
        is_dir: bool,
    ) {
        let inode_index = global_inode_num - 1;
        let group_id = inode_index / self.super_block.inodes_per_group as usize;
        let local_inode_num = inode_index % self.super_block.inodes_per_group as usize;
        let block_bitmap_size = self.super_block.inodes_per_group as usize / 8;
        self.block_groups[group_id].dealloc_inode(
            block_device.clone(),
            local_inode_num,
            is_dir,
            self.super_block.inode_size as usize,
            self.block_size(),
            block_bitmap_size,
        );
        self.write_group_desc(group_id);
        self.write_superblock();
    }

    pub fn add_orphan_inode(&self, inode_num: usize) {
        self.super_block.orphan_inodes.write().push(inode_num);
    }

    pub fn alloc_one_block(&self, block_device: Arc<dyn BlockDevice>) -> usize {
        let block_bitmap_size = self.super_block.blocks_per_group as usize / 8;
        let bs = self.block_size();
        for (i, group) in self.block_groups.iter().enumerate() {
            if let Some(local_start) = group.alloc_one_block(
                block_device.clone(),
                bs,
                block_bitmap_size,
            ) {
                self.super_block.inner.write().free_blocks_count -= 1;
                let global_start =
                    local_start + self.super_block.blocks_per_group as usize * i;
                let zeroes = vec![0u8; bs];
                self.block_device
                    .write(global_start * bs, &zeroes);
                self.write_group_desc(i);
                self.write_superblock();
                return global_start;
            }
        }
        panic!("No available block in any block group!");
    }

    pub fn alloc_block(
        &self,
        block_device: Arc<dyn BlockDevice>,
        block_count: usize,
    ) -> Vec<(usize, u32)> {
        let block_bitmap_size = self.super_block.blocks_per_group as usize / 8;
        let bs = self.block_size();
        let mut result = Vec::new();
        let mut remaining = block_count;

        for (i, group) in self.block_groups.iter().enumerate() {
            if remaining == 0 {
                break;
            }
            let allocated = group.alloc_block(
                block_device.clone(),
                bs,
                block_bitmap_size,
                remaining,
            );
            if allocated.is_empty() {
                continue;
            }
            for (local_start, count) in allocated {
                let global_start =
                    local_start + self.super_block.blocks_per_group as usize * i;
                result.push((global_start, count));
                remaining -= count as usize;
                self.super_block.inner.write().free_blocks_count -= count as u64;
                let zeroes = vec![0u8; bs];
                for off in 0..count as usize {
                    self.block_device
                        .write((global_start + off) * bs, &zeroes);
                }
                if remaining == 0 {
                    break;
                }
            }
            self.write_group_desc(i);
            self.write_superblock();
        }
        result
    }

    pub fn dealloc_block(
        &self,
        block_device: Arc<dyn BlockDevice>,
        block_num: usize,
        block_count: usize,
    ) {
        let group_id = block_num / self.super_block.blocks_per_group as usize;
        let local_block_num = block_num % self.super_block.blocks_per_group as usize;
        let block_bitmap_size = self.super_block.blocks_per_group as usize / 8;
        self.block_groups[group_id].dealloc_block(
            block_device.clone(),
            local_block_num,
            block_count,
            self.super_block.block_size as usize,
            block_bitmap_size,
        );
        self.super_block.inner.write().free_blocks_count += block_count as u64;
        self.write_group_desc(group_id);
        self.write_superblock();
    }

    /// Compute a bitmap checksum: crc32c(s_csum_seed, bitmap_data).
    /// Per the kernel, the group number is NOT included in the bitmap checksum.
    fn compute_bitmap_csum(&self, bitmap_block: usize, bitmap_bytes: usize) -> u32 {
        let data = read_block(&self.block_device, bitmap_block, self.block_size());
        crc32c(self.super_block.checksum_seed, &data[..bitmap_bytes.min(data.len())])
    }

    /// Write the group descriptor back to disk with updated counters and
    /// recomputed checksums (metadata_csum).  This is required because
    /// alloc/dealloc modify the bitmaps and in-memory counters, but the
    /// on-disk group descriptor was previously never updated.
    pub fn write_group_desc(&self, group_id: usize) {
        if self.super_block.feature_ro_compat & 0x400 == 0 {
            return;
        }
        let block_size = self.block_size();
        let desc_size = core::mem::size_of::<Ext4GroupDescDisk>();
        let gdt_block = (EXT4_SUPERBLOCK_OFFSET / block_size) + 1;
        let desc_per_block = block_size / desc_size;
        let block_num = gdt_block + group_id / desc_per_block;
        let offset_in_block = (group_id % desc_per_block) * desc_size;

        let group = &self.block_groups[group_id];
        let group_num = group.group_num;

        // Snapshot in-memory counters
        let free_blocks = group.free_blocks_count();
        let free_inodes = group.free_inodes_count();
        let used_dirs = group.used_dirs_count();
        let itable_unused = group.itable_unused();

        // Compute bitmap checksums from the current on-disk bitmaps
        let block_bitmap_csum = self.compute_bitmap_csum(
            group.block_bitmap as usize,
            self.super_block.blocks_per_group as usize / 8,
        );
        let inode_bitmap_csum = self.compute_bitmap_csum(
            group.inode_bitmap as usize,
            self.super_block.inodes_per_group as usize / 8,
        );

        // Read-modify-write the group descriptor block
        let mut data = read_block(&self.block_device, block_num, block_size);
        let gdp = unsafe {
            &mut *(data.as_mut_ptr().add(offset_in_block) as *mut Ext4GroupDescDisk)
        };
        gdp.set_free_blocks_count(free_blocks);
        gdp.set_free_inodes_count(free_inodes);
        gdp.set_used_dirs_count(used_dirs);
        gdp.set_itable_unused(itable_unused);
        gdp.set_block_bitmap_csum(block_bitmap_csum);
        gdp.set_inode_bitmap_csum(inode_bitmap_csum);
        // Zero the descriptor checksum field before computing
        gdp.set_checksum(0);

        // Compute the group descriptor checksum (metadata_csum variant)
        let gdp_bytes = &data[offset_in_block..offset_in_block + desc_size];
        let group_num_le = (group_num).to_le_bytes();
        let mut csum = crc32c(self.super_block.checksum_seed, &group_num_le);
        csum = crc32c(csum, &gdp_bytes[..0x1E]);
        csum = crc32c(csum, &[0u8, 0u8]);
        if desc_size > 0x20 {
            csum = crc32c(csum, &gdp_bytes[0x20..desc_size]);
        }
        let desc_csum = (csum & 0xFFFF) as u16;
        gdp.set_checksum(desc_csum);

        write_block(&self.block_device, block_num, &data, block_size);
    }

    /// Write the superblock back to disk with updated free counts and a
    /// recomputed superblock checksum.
    pub fn write_superblock(&self) {
        if self.super_block.feature_ro_compat & 0x400 == 0 {
            return;
        }
        let block_size = self.block_size();
        let (free_inodes, free_blocks) = {
            let inner = self.super_block.inner.read();
            (inner.free_inodes_count, inner.free_blocks_count)
        };

        let mut data = read_block(&self.block_device, 0, block_size);
        let sb = unsafe {
            &mut *(data.as_mut_ptr().add(EXT4_SUPERBLOCK_OFFSET) as *mut Ext4SuperBlockDisk)
        };
        sb.set_free_inodes_count(free_inodes);
        sb.set_free_blocks_count(free_blocks);
        // Zero the superblock checksum field before computing
        sb.checksum = 0;

        // Superblock checksum: crc32c(~0, sb_data[0..0x3FC])
        let csum = crc32c(!0, &data[EXT4_SUPERBLOCK_OFFSET..EXT4_SUPERBLOCK_OFFSET + 0x3FC]);
        sb.checksum = csum;

        write_block(&self.block_device, 0, &data, block_size);
    }
}

impl Ext4FileSystem {
    pub fn block_size(&self) -> usize {
        self.super_block.block_size as usize
    }
}
