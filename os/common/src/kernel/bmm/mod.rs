//! Basic Memory Manager (bmm) — microkernel-style page-table engine.
//!
//! # Responsibility
//!
//! `bmm` is the **only** kernel component that directly manipulates hardware
//! page tables.  It provides three groups of functionality:
//!
//! | Group              | Purpose                                         |
//! |--------------------|-------------------------------------------------|
//! | Address-space ops  | Create / destroy / switch address spaces        |
//! | Mapping primitives | `map`, `unmap`, `grant` — called by usermode mm |
//! | Page-fault catch   | Catch hardware #PF, package as IPC to usermode  |
//! | TLB maintenance    | Invalidate after every page-table mutation      |
//!
//! # Design (microkernel pattern)
//!
//! `bmm` does **not** allocate physical memory or decide policy.
//! When a page fault occurs it:
//!
//! 1. Records the faulting address and cause.
//! 2. Packages them into an `IpcPageFault` message.
//! 3. Sends the message to the user-space mm server (via the IPC subsystem).
//!
//! The user-space mm server then decides what to do and calls back into
//! the kernel via `map` / `unmap` / `grant` syscalls.

use crate::arch::base::mm::page_table::PageTable;
use crate::arch::base::mm::page_table::{tlb_invalidate, tlb_invalidate_addr};
use crate::arch::base::mm::page_table::PTEFlags;
use crate::arch::base::mm::page_table::PageTableEntry;
use crate::arch::base::mm::VirtAddr;
use crate::arch::base::mm::VirtPageNum;
use crate::arch::base::mm::PhysAddr;
use crate::arch::base::mm::PhysPageNum;
use crate::arch::base::mm::{alloc_page, free_page};
use crate::arch::base::config::PAGE_SIZE;
use spin::Mutex;

use crate::kernel::trap::PageFaultCause;
pub use crate::kernel::ipc::{IpcPageFault, MapRequest, GrantRequest, UnmapRequest};

// ---------------------------------------------------------------------------
// AddressSpace
// ---------------------------------------------------------------------------

/// Unique identifier for an address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct AddressSpaceId(pub usize);

/// A virtual address space, backed by an AArch64 page table.
pub struct AddressSpace {
    pub id: AddressSpaceId,
    pub page_table: PageTable,
}

impl AddressSpace {
    /// Create a new, empty address space with a freshly allocated root table.
    pub fn new(id: AddressSpaceId) -> Self {
        AddressSpace {
            id,
            page_table: PageTable::new(),
        }
    }

    /// Reconstruct an address space handle from a raw TTBR value.
    ///
    /// The returned handle does **not** own the root table — use this only
    /// for operations like page-fault handling where the address space is
    /// known to outlive the handle.
    pub fn from_token(id: AddressSpaceId, ttbr: usize) -> Self {
        AddressSpace {
            id,
            page_table: PageTable::from_token(ttbr),
        }
    }

    /// Return the hardware page-table root token (TTBR0_EL1 / TTBR1_EL1 value).
    pub fn token(&self) -> usize {
        self.page_table.token()
    }
}

// ---------------------------------------------------------------------------
// Map flags
// ---------------------------------------------------------------------------

/// Permission and caching flags for a virtual-memory mapping.
///
/// These map directly to `PTEFlags` but use friendlier names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MapFlags(pub(crate) u16);

impl MapFlags {
    pub const READ:    u16 = PTEFlags::R;
    pub const WRITE:   u16 = PTEFlags::W;
    pub const EXEC:    u16 = PTEFlags::X;
    pub const USER:    u16 = PTEFlags::U;
    pub const GLOBAL:  u16 = PTEFlags::G;
    pub const COW:     u16 = PTEFlags::COW;
    pub const SHARED:  u16 = PTEFlags::S;

    pub const RW:   u16 = Self::READ | Self::WRITE;
    pub const RWX:  u16 = Self::READ | Self::WRITE | Self::EXEC;
    pub const RX:   u16 = Self::READ | Self::EXEC;

    pub const fn empty() -> Self { MapFlags(0) }

    pub fn contains(&self, f: u16) -> bool { self.0 & f != 0 }

    pub fn to_pte_flags(&self) -> PTEFlags {
        let mut f = PTEFlags { bits: self.0 };
        f.insert(PTEFlags::V);
        f.insert(PTEFlags::A);
        f.insert(PTEFlags::D);
        f
    }
}

// ---------------------------------------------------------------------------
// Mapping primitives — called by user-space mm via syscalls
// ---------------------------------------------------------------------------

/// Map a virtual page to a physical frame in `addr_space`.
///
/// # Arguments
/// * `addr_space` — target address space.
/// * `vaddr`      — virtual address (will be page-aligned).
/// * `paddr`      — physical address of the frame to map.
/// * `flags`      — access permissions.
///
/// # Returns
/// `Ok(())` on success, or an error code.
pub fn map(
    addr_space: &mut AddressSpace,
    vaddr: usize,
    paddr: usize,
    flags: MapFlags,
) -> Result<(), MapError> {
    let va = VirtAddr::from(vaddr);
    let vpn = VirtPageNum::from(va.floor());
    let ppn = PhysPageNum::from(PhysAddr::from(paddr));

    // Reject double-mapping
    if addr_space.page_table.translate_vpn_to_pte(vpn).is_some_and(|p| p.is_valid()) {
        return Err(MapError::AlreadyMapped);
    }

    addr_space.page_table.map(vpn, ppn, flags.to_pte_flags());
    tlb_invalidate_addr(va);
    Ok(())
}

/// Unmap a virtual page in `addr_space`.
///
/// The physical frame is **not** freed — that decision belongs to the
/// user-space mm server.  Use `unmap_and_free()` to release the frame.
pub fn unmap(addr_space: &mut AddressSpace, vaddr: usize) -> Result<usize, MapError> {
    let va = VirtAddr::from(vaddr);
    let vpn = VirtPageNum::from(va.floor());

    let pte = addr_space
        .page_table
        .translate_vpn_to_pte(vpn)
        .ok_or(MapError::NotMapped)?;

    if !pte.is_valid() {
        return Err(MapError::NotMapped);
    }

    let paddr = PhysAddr::from(PhysPageNum::from(pte.ppn().0)).0;

    addr_space.page_table.unmap(vpn);
    tlb_invalidate_addr(va);
    Ok(paddr)
}

/// Unmap and immediately free the backing physical page.
pub fn unmap_and_free(addr_space: &mut AddressSpace, vaddr: usize) -> Result<(), MapError> {
    let paddr = unmap(addr_space, vaddr)?;
    free_page(paddr);
    Ok(())
}

/// Grant (transfer) a physical frame from one address space to another.
///
/// Unmaps `vaddr` in `src` and maps the same physical frame at `vaddr`
/// in `dst` with the given flags.
///
/// This is the kernel-side implementation of the microkernel `Grant` IPC.
pub fn grant(
    src: &mut AddressSpace,
    dst: &mut AddressSpace,
    vaddr: usize,
    flags: MapFlags,
) -> Result<(), MapError> {
    let paddr = unmap(src, vaddr)?;
    map(dst, vaddr, paddr, flags)
}

/// Remap (change permissions on) an already-mapped page.
pub fn remap(addr_space: &mut AddressSpace, vaddr: usize, flags: MapFlags) -> Result<(), MapError> {
    let va = VirtAddr::from(vaddr);
    let vpn = VirtPageNum::from(va.floor());

    if !addr_space.page_table.translate_vpn_to_pte(vpn).is_some_and(|p| p.is_valid()) {
        return Err(MapError::NotMapped);
    }

    addr_space.page_table.remap(vpn, flags.to_pte_flags());
    tlb_invalidate_addr(va);
    Ok(())
}

// ---------------------------------------------------------------------------
// Page-fault handling
// ---------------------------------------------------------------------------

/// Global fault queue — in a real microkernel this would be a channel to
/// the user-space mm server.  For now we use a fixed-size ring buffer.
static FAULT_QUEUE: Mutex<FaultQueue> = Mutex::new(FaultQueue::new());

const FAULT_QUEUE_CAPACITY: usize = 64;

struct FaultQueue {
    items: [Option<IpcPageFault>; FAULT_QUEUE_CAPACITY],
    head: usize,
    tail: usize,
    count: usize,
}

impl FaultQueue {
    const fn new() -> Self {
        FaultQueue {
            items: [const { None }; FAULT_QUEUE_CAPACITY],
            head: 0,
            tail: 0,
            count: 0,
        }
    }

    fn push(&mut self, fault: IpcPageFault) -> Result<(), IpcPageFault> {
        if self.count >= FAULT_QUEUE_CAPACITY {
            return Err(fault);
        }
        self.items[self.tail] = Some(fault);
        self.tail = (self.tail + 1) % FAULT_QUEUE_CAPACITY;
        self.count += 1;
        Ok(())
    }

    fn pop(&mut self) -> Option<IpcPageFault> {
        if self.count == 0 {
            return None;
        }
        let fault = self.items[self.head].take();
        self.head = (self.head + 1) % FAULT_QUEUE_CAPACITY;
        self.count -= 1;
        fault
    }
}

/// Called from the arch trap handler when a page fault occurs.
///
/// Packages the fault into an `IpcPageFault` and queues it for delivery
/// to the user-space mm server.  Does **not** allocate memory — that is
/// the mm server's responsibility.
///
/// Returns `true` if the fault was successfully queued, `false` if the
/// queue is full (which indicates the mm server is overloaded / dead).
pub fn handle_page_fault(
    addr_space_id: AddressSpaceId,
    fault_vaddr: usize,
    cause: PageFaultCause,
) -> bool {
    let fault = IpcPageFault {
        addr_space_id,
        fault_vaddr,
        cause,
    };
    FAULT_QUEUE.lock().push(fault).is_ok()
}

/// Dequeue the oldest pending page fault.
///
/// Called by the IPC delivery path to forward faults to the mm server.
pub fn dequeue_fault() -> Option<IpcPageFault> {
    FAULT_QUEUE.lock().pop()
}

/// Return the number of pending page faults.
pub fn pending_fault_count() -> usize {
    FAULT_QUEUE.lock().count
}

// ---------------------------------------------------------------------------
// TLB maintenance
// ---------------------------------------------------------------------------

/// Invalidate the entire TLB (all ASIDs).
pub fn tlb_flush_all() {
    tlb_invalidate();
}

/// Invalidate a single virtual address in the TLB.
pub fn tlb_flush_addr(vaddr: usize) {
    tlb_invalidate_addr(VirtAddr::from(vaddr));
}

// ---------------------------------------------------------------------------
// Helper — translate a VA in the given address space
// ---------------------------------------------------------------------------

/// Translate a virtual address to a physical address in the given space.
pub fn translate(addr_space: &AddressSpace, vaddr: usize) -> Option<usize> {
    addr_space.page_table.translate_va_to_pa(VirtAddr::from(vaddr))
}

/// Return true if `vaddr` is currently mapped in `addr_space`.
pub fn is_mapped(addr_space: &AddressSpace, vaddr: usize) -> bool {
    let vpn = VirtPageNum::from(VirtAddr::from(vaddr).floor());
    addr_space.page_table.translate_vpn_to_pte(vpn)
        .is_some_and(|p| p.is_valid())
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapError {
    /// The virtual address is already mapped.
    AlreadyMapped,
    /// The virtual address is not mapped.
    NotMapped,
    /// Out of physical memory (page-table allocation failed).
    OutOfMemory,
    /// Invalid argument (e.g., null pointer, bad alignment).
    InvalidArgument,
}

// ---------------------------------------------------------------------------
// Kernel-mapped PageTable factory
// ---------------------------------------------------------------------------

/// Create a fresh PageTable with kernel identity mappings already installed.
///
/// The new table contains:
/// - L0[0] → L1 table
/// - L1[0] → L2_LO table (VA 0x0–0x3FFF_FFFF: user pages + MMIO)
/// - L1[1] → L2_MID table (VA 0x40000000–0x7FFF_FFFF)
///   - L2_MID[*] = 512 × 2 MiB kernel-only identity blocks
///   - Each block is replaced by an L3 table when user pages are mapped
/// - L2_LO device blocks for GIC / UART / VirtIO
///
/// User-space pages (L2_LO[0]-L2_LO[0x47]) start empty.
/// All intermediate pages are tracked via `PageTable::track_frame` and
/// will be freed when the PageTable is dropped.
#[cfg(target_arch = "aarch64")]
pub fn create_kernel_mapped_page_table() -> Result<PageTable, MapError> {
    let mut pt = PageTable::new();

    // Allocate L1 table
    let l1_pa = alloc_page().ok_or(MapError::OutOfMemory)?;
    let mut l1_ppn = PhysPageNum::from(l1_pa >> 12);
    unsafe { core::ptr::write_bytes((l1_pa) as *mut u8, 0, PAGE_SIZE); }
    pt.track_frame(l1_ppn);

    // L0[0] → table descriptor for L1
    let mut root_ppn = pt.root_ppn;
    let root_table = unsafe { root_ppn.get_pte_array_mut() };
    root_table[0] = PageTableEntry::new_table(l1_ppn);

    // Allocate L2_LO table
    let l2_lo_pa = alloc_page().ok_or(MapError::OutOfMemory)?;
    let mut l2_lo_ppn = PhysPageNum::from(l2_lo_pa >> 12);
    unsafe { core::ptr::write_bytes((l2_lo_pa) as *mut u8, 0, PAGE_SIZE); }
    pt.track_frame(l2_lo_ppn);

    // L1[0] → table descriptor for L2_LO
    let l1_table = unsafe { l1_ppn.get_pte_array_mut() };
    l1_table[0] = PageTableEntry::new_table(l2_lo_ppn);

    // L1[1] → L2_MID table (replaces the old 1 GiB block).
    //
    // A 1 GiB block at L1 stops the hardware page-table walk, making it
    // impossible to create fine-grained L3 mappings for user programs
    // loaded in this VA range (0x4000_0000–0x7FFF_FFFF).
    //
    // Instead we place a table descriptor here and populate every L2 slot
    // with a 2 MiB kernel-only identity block.  When user pages are later
    // mapped via find_pte_create, the per-page mapping logic will replace
    // the affected 2 MiB block with an L3 table descriptor automatically.
    let l2_mid_pa = alloc_page().ok_or(MapError::OutOfMemory)?;
    let mut l2_mid_ppn = PhysPageNum::from(l2_mid_pa >> 12);
    unsafe { core::ptr::write_bytes((l2_mid_pa) as *mut u8, 0, PAGE_SIZE); }
    pt.track_frame(l2_mid_ppn);
    l1_table[1] = PageTableEntry::new_table(l2_mid_ppn);

    // Fill L2_MID with 512 × 2 MiB identity blocks (kernel-only, EL0 no access).
    let l2_mid = unsafe { l2_mid_ppn.get_pte_array_mut() };
    for i in 0..512usize {
        let pa = 0x40000000usize + i * 0x200000; // 2 MiB stride
        l2_mid[i] = PageTableEntry {
            bits: (pa & 0x0000_FFFF_FFE0_0000) // output address [47:21]
                | (2 << 2)     // AttrIndx 2 = normal WB
                | (1 << 5)     // NS
                | (0b11 << 8)  // inner shareable
                | (0b00 << 6)  // AP = EL1 RW, EL0 no access
                | (1 << 10)    // AF
                | (1 << 54)    // UXN
                | 0b01,        // block, valid
        };
    }

    // Copy device block entries from kernel L2_LO
    let kernel_l2_lo_pa = *crate::KERNEL_L2_LOW_PA.lock();
    let kernel_l2_lo = unsafe {
        &*(kernel_l2_lo_pa as *const [u64; 512])
    };
    let our_l2_lo = unsafe { l2_lo_ppn.get_pte_array_mut() };

    // Copy the exact PTE values from the kernel table
    our_l2_lo[0x48] = PageTableEntry { bits: kernel_l2_lo[0x48] as usize };
    our_l2_lo[0x50] = PageTableEntry { bits: kernel_l2_lo[0x50] as usize };

    Ok(pt)
}

#[cfg(target_arch = "riscv64")]
pub fn create_kernel_mapped_page_table() -> Result<PageTable, MapError> {
    let mut pt = PageTable::new();

    // RAM 512MB：0x8000_0000–0xA000_0000，256 个 2MB 超级页，RWX 内核态（identity）
    let ram_flags = PTEFlags { bits: PTEFlags::R | PTEFlags::W | PTEFlags::X };
    for i in 0..256usize {
        let pa = 0x8000_0000usize + i * 0x20_0000;
        let pte = pt
            .get_entry_at_level_mut(VirtPageNum::from(pa >> 12), 1)
            .ok_or(MapError::OutOfMemory)?;
        *pte = PageTableEntry::new(PhysPageNum::from(pa >> 12), ram_flags);
    }

    // MMIO：PLIC 0x0C00_0000、UART+virtio 0x1000_0000，2MB 超级页，RW 内核态（不执行）
    let mmio_flags = PTEFlags { bits: PTEFlags::R | PTEFlags::W };
    for pa in [0x0C00_0000usize, 0x1000_0000usize] {
        let pte = pt
            .get_entry_at_level_mut(VirtPageNum::from(pa >> 12), 1)
            .ok_or(MapError::OutOfMemory)?;
        *pte = PageTableEntry::new(PhysPageNum::from(pa >> 12), mmio_flags);
    }

    Ok(pt)
}

// ---------------------------------------------------------------------------
// Clone user-space mappings from one PageTable to another
// ---------------------------------------------------------------------------

/// Copy every mapped user page from `src` to `dst` with fresh physical pages.
///
/// Performs a full four-level walk of `src`, cloning every EL0-accessible
/// (AP[1]=1) 4 KiB page — program segments, user stack (L0[255]) and mmap
/// regions (VA 4 GiB+) included.
///
/// Kernel identity mappings (the L1[1] RAM block and device blocks) have
/// AP[1]=0 and are skipped automatically — `dst` is assumed to already
/// contain them (i.e. was created via `create_kernel_mapped_page_table`).
pub fn clone_user_mappings(
    src: &PageTable,
    dst: &mut PageTable,
) -> Result<(), MapError> {
    clone_user_range(src, dst, 0, usize::MAX)
}

/// Like [`clone_user_mappings`] but only clones pages whose VA falls in
/// `[start_va, end_va)`.  Used by exec to carry the liblinux image into the
/// new address space without dragging along the old program's pages.
#[cfg(target_arch = "aarch64")]
pub fn clone_user_range(
    src: &PageTable,
    dst: &mut PageTable,
    start_va: usize,
    end_va: usize,
) -> Result<(), MapError> {
    const PA_MASK: usize = 0x0000_FFFF_FFFF_F000;
    const EL0_BIT: usize = 1 << 6; // AP[1] — EL0 accessible

    let l0_ppn = src.root_ppn;
    for l0_idx in 0..512usize {
        let l0_bits = unsafe { read_pte_raw(l0_ppn, l0_idx) };
        // L0 entries are always table descriptors (blocks are invalid at L0).
        if l0_bits & 0b11 != 0b11 { continue; }
        let l1_ppn = PhysPageNum::from((l0_bits & PA_MASK) >> 12);

        for l1_idx in 0..512usize {
            let l1_bits = unsafe { read_pte_raw(l1_ppn, l1_idx) };
            if l1_bits & 1 == 0 { continue; }
            // 1 GiB blocks only exist as the EL1-only kernel identity map.
            if l1_bits & 0b10 == 0 { continue; }
            let l2_ppn = PhysPageNum::from((l1_bits & PA_MASK) >> 12);

            for l2_idx in 0..512usize {
                let l2_bits = unsafe { read_pte_raw(l2_ppn, l2_idx) };
                if l2_bits & 1 == 0 { continue; }

                if l2_bits & 0b10 == 0 {
                    // 2 MiB block. Device blocks are EL1-only → skipped here.
                    if l2_bits & EL0_BIT == 0 { continue; }
                    let src_base = l2_bits & PA_MASK;
                    let flags = PageTableEntry { bits: l2_bits }.flags();
                    for i in 0..512usize {
                        let va = (l0_idx << 39) | (l1_idx << 30) | (l2_idx << 21) | (i << 12);
                        if va < start_va || va >= end_va { continue; }
                        let dst_pa = alloc_page().ok_or(MapError::OutOfMemory)?;
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                (src_base + i * PAGE_SIZE) as *const u8,
                                dst_pa as *mut u8,
                                PAGE_SIZE,
                            );
                        }
                        dst.map(
                            VirtPageNum::from(va >> 12),
                            PhysPageNum::from(dst_pa >> 12),
                            flags,
                        );
                    }
                    continue;
                }

                let l3_ppn = PhysPageNum::from((l2_bits & PA_MASK) >> 12);
                for l3_idx in 0..512usize {
                    let l3_bits = unsafe { read_pte_raw(l3_ppn, l3_idx) };
                    if l3_bits & 1 == 0 { continue; }
                    if l3_bits & EL0_BIT == 0 { continue; } // not a user page

                    let va = (l0_idx << 39) | (l1_idx << 30) | (l2_idx << 21) | (l3_idx << 12);
                    if va < start_va || va >= end_va { continue; }

                    let src_pa = l3_bits & PA_MASK;
                    let dst_pa = alloc_page().ok_or(MapError::OutOfMemory)?;
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            src_pa as *const u8,
                            dst_pa as *mut u8,
                            PAGE_SIZE,
                        );
                    }
                    let pte = PageTableEntry { bits: l3_bits };
                    dst.map(
                        VirtPageNum::from(va >> 12),
                        PhysPageNum::from(dst_pa >> 12),
                        pte.flags(),
                    );
                }
            }
        }
    }

    Ok(())
}

#[cfg(target_arch = "riscv64")]
pub fn clone_user_range(
    src: &PageTable,
    dst: &mut PageTable,
    start_va: usize,
    end_va: usize,
) -> Result<(), MapError> {
    // Kernel mappings use supervisor-only 2 MiB leaves. User mappings
    // created by the ELF loader and native mmap use 4 KiB leaves.
    for (i, root) in unsafe { src.root_ppn.get_pte_array() }.iter().enumerate() {
        if !root.is_table() { continue; }
        for (j, middle) in unsafe { root.ppn().get_pte_array() }.iter().enumerate() {
            if !middle.is_table() { continue; }
            for (k, leaf) in unsafe { middle.ppn().get_pte_array() }.iter().enumerate() {
                if !leaf.is_block_or_page() || !leaf.is_user() { continue; }
                let vpn = VirtPageNum::from((i << 18) | (j << 9) | k);
                let va = VirtAddr::from(vpn).0;
                if va < start_va || va >= end_va { continue; }
                let dst_entry = dst.find_pte_create(vpn).ok_or(MapError::OutOfMemory)?;
                let pa = alloc_page().ok_or(MapError::OutOfMemory)?;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        PhysAddr::from(leaf.ppn()).0 as *const u8,
                        pa as *mut u8,
                        PAGE_SIZE,
                    );
                }
                *dst_entry = PageTableEntry::new(PhysPageNum::from(pa >> 12), leaf.flags());

            }
        }
    }
    Ok(())
}

/// Read a raw u64 PTE from a page table at the given index.
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn read_pte_raw(ppn: PhysPageNum, idx: usize) -> usize {
    let pa = PhysAddr::from(ppn).0;
    let table = &*(pa as *const [usize; 512]);
    table[idx]
}

// ---------------------------------------------------------------------------
// Global address-space table
// ---------------------------------------------------------------------------

const MAX_AS: usize = 128;

struct AsEntry {
    id: AddressSpaceId,
    page_table: PageTable,
    generation: u16,
}

struct AsTable {
    slots: [Option<AsEntry>; MAX_AS],
    count: usize,
    generations: [u16; MAX_AS],
}

impl AsTable {
    const fn new() -> Self {
        AsTable {
            slots: [const { None }; MAX_AS],
            count: 0,
            generations: [0; MAX_AS],
        }
    }

    fn alloc(&mut self, pt: PageTable) -> Option<AddressSpaceId> {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if slot.is_none() {
                let gen = if self.generations[i] == 0 { 1 }
                          else { self.generations[i].wrapping_add(1) };
                self.generations[i] = gen;
                let id = AddressSpaceId(((gen as usize) << 16) | i);
                *slot = Some(AsEntry { id, page_table: pt, generation: gen });
                self.count += 1;
                return Some(id);
            }
        }
        None
    }

    fn free(&mut self, id: AddressSpaceId) -> Option<PageTable> {
        let idx = id.0 & 0xFFFF;
        if idx >= MAX_AS { return None; }
        let entry = self.slots[idx].take()?;
        if entry.id != id {
            self.slots[idx] = Some(entry);
            return None;
        }
        self.count -= 1;
        Some(entry.page_table)
    }

    fn get_mut(&mut self, id: AddressSpaceId) -> Option<&mut AsEntry> {
        let idx = id.0 & 0xFFFF;
        let slot = self.slots.get_mut(idx)?;
        slot.as_mut().filter(|e| e.id == id)
    }
}

pub static AS_TABLE: Mutex<AsTable> = Mutex::new(AsTable::new());

/// Allocate a new address space with kernel identity mappings.
pub fn create_address_space() -> Result<AddressSpaceId, MapError> {
    let pt = create_kernel_mapped_page_table()?;
    AS_TABLE.lock().alloc(pt).ok_or(MapError::OutOfMemory)
}

/// Register a pre-built PageTable into the AS table.
///
/// Returns the newly allocated `AddressSpaceId` together with the TTBR0 token.
/// The PageTable is moved into the table and must not be used afterwards.
pub fn register_page_table(pt: PageTable) -> Option<(AddressSpaceId, usize)> {
    let mut table = AS_TABLE.lock();
    let id = table.alloc(pt)?;
    let ttbr0 = table.get_mut(id).unwrap().page_table.token();
    Some((id, ttbr0))
}

/// Remove an address space from the table, freeing its page-table pages.
/// Does nothing if the ASID does not exist.
pub fn unregister_address_space(id: AddressSpaceId) {
    let mut table = AS_TABLE.lock();
    table.free(id);
}

/// Destroy an address space, freeing all its page-table pages.
pub fn destroy_address_space(id: AddressSpaceId) -> Result<(), MapError> {
    let mut table = AS_TABLE.lock();
    let _pt = table.free(id).ok_or(MapError::InvalidArgument)?;
    // PageTable Drop frees all tracked pages
    Ok(())
}

/// Get the TTBR0 token (physical page-table root) for `id`.
pub fn get_ttbr0(id: AddressSpaceId) -> Option<usize> {
    let mut table = AS_TABLE.lock();
    table.get_mut(id).map(|e| e.page_table.token())
}

/// Execute a closure with mutable access to an address space's PageTable.
pub fn with_page_table_mut<R>(
    id: AddressSpaceId,
    f: impl FnOnce(&mut PageTable) -> R,
) -> Option<R> {
    let mut table = AS_TABLE.lock();
    let entry = table.get_mut(id)?;
    Some(f(&mut entry.page_table))
}

/// Map a page into a specific address space (allocating a physical page).
/// Similar to sys_map_page but targets a specific AS.
pub fn map_page_in_as(
    asid: AddressSpaceId,
    vaddr: usize,
    paddr: usize,
    prot: u16,
) -> Result<(), MapError> {
    let va = VirtAddr::from(vaddr);
    let vpn = VirtPageNum::from(va.floor());
    let ppn = PhysPageNum::from(PhysAddr::from(paddr));

    let mut flags = crate::kernel::bmm::MapFlags::empty();
    flags.0 |= MapFlags::USER;
    if prot & 1 != 0 { flags.0 |= MapFlags::READ; }
    if prot & 2 != 0 { flags.0 |= MapFlags::WRITE; }
    if prot & 4 != 0 { flags.0 |= MapFlags::EXEC; }

    let pte_flags = flags.to_pte_flags();
    let mut table = AS_TABLE.lock();
    let entry = table.get_mut(asid).ok_or(MapError::InvalidArgument)?;
    entry.page_table.map(vpn, ppn, pte_flags);
    Ok(())
}

/// Walk all registered address spaces and print any physical page that
/// overlaps with `[range_start, range_end)`.  Used for debugging double-free
/// or double-allocation bugs.
pub fn check_all_as_overlap(range_start: usize, range_end: usize) {
    const PA_MASK: usize = 0x0000_FFFF_FFFF_F000;
    let as_table = AS_TABLE.lock();
    for slot in as_table.slots.iter() {
        let entry = match slot {
            Some(ref e) => e,
            None => continue,
        };
        let pt = &entry.page_table;

        // Check L0 root
        let l0_pa = crate::arch::base::mm::PhysAddr::from(pt.root_ppn).0;
        if l0_pa >= range_start && l0_pa + 4096 <= range_end {
            crate::print_uart("[OVERLAP] L0 root asid=");
            crate::print_uart_hex(entry.id.0 as u64);
            crate::print_uart(" pa=");
            crate::print_uart_hex(l0_pa as u64);
            crate::print_uart("\n");
        }

        // Walk L0
        for l0_idx in 0..512usize {
            let l0_bits = unsafe {
                let table = &*(l0_pa as *const [usize; 512]);
                table[l0_idx]
            };
            if l0_bits & 0b11 != 0b11 { continue; }
            let l1_pa = l0_bits & PA_MASK;
            if l1_pa >= range_start && l1_pa + 4096 <= range_end {
                crate::print_uart("[OVERLAP] L1 table asid=");
                crate::print_uart_hex(entry.id.0 as u64);
                crate::print_uart(" pa=");
                crate::print_uart_hex(l1_pa as u64);
                crate::print_uart("\n");
            }

            // Walk L1
            for l1_idx in 0..512usize {
                let l1_bits = unsafe {
                    let table = &*(l1_pa as *const [usize; 512]);
                    table[l1_idx]
                };
                if l1_bits & 1 == 0 { continue; }
                if l1_bits & 0b10 == 0 { continue; } // skip blocks
                let l2_pa = l1_bits & PA_MASK;
                if l2_pa >= range_start && l2_pa + 4096 <= range_end {
                    crate::print_uart("[OVERLAP] L2 table asid=");
                    crate::print_uart_hex(entry.id.0 as u64);
                    crate::print_uart(" pa=");
                    crate::print_uart_hex(l2_pa as u64);
                    crate::print_uart("\n");
                }

                // Walk L2
                for l2_idx in 0..512usize {
                    let l2_bits = unsafe {
                        let table = &*(l2_pa as *const [usize; 512]);
                        table[l2_idx]
                    };
                    if l2_bits & 1 == 0 { continue; }
                    if l2_bits & 0b10 == 0 { continue; } // skip blocks
                    let l3_pa = l2_bits & PA_MASK;
                    if l3_pa >= range_start && l3_pa + 4096 <= range_end {
                        crate::print_uart("[OVERLAP] L3 table asid=");
                        crate::print_uart_hex(entry.id.0 as u64);
                        crate::print_uart(" pa=");
                        crate::print_uart_hex(l3_pa as u64);
                        crate::print_uart("\n");
                    }

                    // Walk L3 — check data pages
                    for l3_idx in 0..512usize {
                        let l3_bits = unsafe {
                            let table = &*(l3_pa as *const [usize; 512]);
                            table[l3_idx]
                        };
                        if l3_bits & 0b11 != 0b11 { continue; }
                        let data_pa = l3_bits & PA_MASK;
                        if data_pa >= range_start && data_pa < range_end {
                            let va = (l0_idx << 39) | (l1_idx << 30) | (l2_idx << 21) | (l3_idx << 12);
                            crate::print_uart("[OVERLAP] DATA asid=");
                            crate::print_uart_hex(entry.id.0 as u64);
                            crate::print_uart(" va=");
                            crate::print_uart_hex(va as u64);
                            crate::print_uart(" pa=");
                            crate::print_uart_hex(data_pa as u64);
                            crate::print_uart("\n");
                        }
                    }
                }
            }
        }
    }
}
