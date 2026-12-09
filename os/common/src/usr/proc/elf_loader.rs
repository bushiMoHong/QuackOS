//! ELF executable loader.
//!
//! Two-layer design:
//!
//! **Low-level** — `load_elf_bytes()` parses ELF from a byte slice, allocates
//! physical pages for every PT_LOAD segment, copies file data, and maps them
//! with user-accessible permissions.  Also sets up a user stack.  This is the
//! direct replacement for the ad-hoc loader in `init.rs`.
//!
//! **High-level** — `spawn_process()` reads the ELF from the filesystem,
//! loads segments, registers VMAs with `MmServer` (when available), creates
//! a process record, and spawns the initial thread.  When `MmServer` is
//! `None` the loader falls back to direct page-table manipulation.

use crate::arch::base::config::PAGE_SIZE;
use crate::arch::base::mm::page_table::PageTable;
use crate::arch::base::mm::{alloc_page, free_page, PhysPageNum, VirtPageNum};
use core::ptr::write_volatile;
use xmas_elf::program::Type;
use xmas_elf::header::Type as ElfType;

use crate::bootinfo::BootInfo;

use crate::kernel::bmm::{is_user_address, MapFlags};
use crate::kernel::sche;
use crate::kernel::trap::context::{new_user_context, user_context_address};
use crate::kernel::trap::thread_trampoline_addr;

use crate::usr::fs::server::FsServer;
use crate::usr::fs::types::OpenFlags;
use crate::usr::mm::server::MmServer;
use crate::usr::proc::proc_table::{ProcessInfo, ProcessTable};
use crate::usr::proc::types::{ProcessId, ProcessPriority};
use crate::usr::task::{TaskId, TaskManager};

// ---------------------------------------------------------------------------
// User-space layout constants
// ---------------------------------------------------------------------------

/// Default top of the user stack (grows down from here).
///
/// aarch64 用 48-bit VA 的 Linux 惯例地址；RISC-V 是 Sv39（39-bit），
/// 用户态地址空间到 0x8000_0000（root[1] 顶部），栈放在其下方。
#[cfg(target_arch = "aarch64")]
pub const USER_STACK_TOP: usize = 0x7FFF_FFF1_0000;
#[cfg(target_arch = "riscv64")]
pub const USER_STACK_TOP: usize = 0x7FFF_F000; // 2GB 用户空间顶部（0x8000_0000 以下）
/// Default number of 4 KiB pages for the initial user stack.
pub const USER_STACK_PAGES: usize = 32; // 128 KiB
/// Default bottom of the user stack.
pub const USER_STACK_BOTTOM: usize = USER_STACK_TOP - USER_STACK_PAGES * PAGE_SIZE;

/// Fixed user-space address where the kernel writes BootInfo.
/// Must match liblinux's `BOOTINFO_ADDR`.
///
/// Placed at a dedicated page well past the end of liblinux's .bss so that
/// the entire BootInfo (including the argv buffer) lives on a clean page
/// with no code to corrupt.
#[cfg(not(target_arch = "riscv64"))]
pub const BOOTINFO_VA: usize = 0x22b000;
#[cfg(target_arch = "riscv64")]
pub const BOOTINFO_VA: usize = 0x20_0000_0000;

// ---------------------------------------------------------------------------
// Page-table helpers
// ---------------------------------------------------------------------------

fn page_align_down(v: usize) -> usize {
    v & !(PAGE_SIZE - 1)
}

fn page_align_up(v: usize) -> usize {
    (v + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)
}

fn map_user_page(
    pt: &mut PageTable,
    vaddr: usize,
    paddr: usize,
    flags: MapFlags,
) -> Result<(), &'static str> {
    let vpn = VirtPageNum::from(vaddr >> 12);
    let result = if !is_user_address(vaddr) {
        Err("User page outside address space")
    } else if pt.find_pte(vpn).is_some_and(|pte| pte.is_valid()) {
        Err("User page already mapped")
    } else {
        let ppn = PhysPageNum::from(paddr >> 12);
        pt.map(vpn, ppn, flags.to_pte_flags()).map_err(|_| "Cannot map user page")
    };
    if result.is_err() {
        free_page(paddr);
    }
    result
}

fn map_user_pages_anon(
    pt: &mut PageTable,
    vaddr_start: usize,
    count: usize,
    flags: MapFlags,
) -> Result<(), &'static str> {
    let end = count.checked_mul(PAGE_SIZE)
        .and_then(|size| vaddr_start.checked_add(size))
        .ok_or("User mapping range overflow")?;
    if count > 0 && (!is_user_address(vaddr_start) || !is_user_address(end - 1)) {
        return Err("User mapping outside address space");
    }
    for va in (vaddr_start..end).step_by(PAGE_SIZE) {
        let pa = alloc_page().ok_or("OOM mapping anonymous user page")?;
        unsafe { core::ptr::write_bytes(pa as *mut u8, 0, PAGE_SIZE); }
        map_user_page(pt, va, pa, flags)?;
    }
    Ok(())
}

fn elf_flags_to_mapf(ph_flags: xmas_elf::program::Flags) -> MapFlags {
    let mut mf = MapFlags::empty();
    mf.0 |= MapFlags::USER;
    if ph_flags.is_read() {
        mf.0 |= MapFlags::READ;
    }
    // Allow writes to all segments — musl places static TLS (builtin_tls)
    // and .got/.data.rel.ro inside the text segment for static PIE binaries.
    mf.0 |= MapFlags::WRITE;
    if ph_flags.is_execute() {
        mf.0 |= MapFlags::EXEC;
    }
    mf
}

/// Copy file data into a newly-allocated page.
///
/// `pa`        — physical address of the destination page
/// `page_va`   — start VA of this page
/// `seg_va`    — start VA of the segment
/// `seg_filesz`— file size of the segment
/// `seg_offset`— file offset of the segment
/// `elf_bytes` — the raw ELF bytes
fn copy_segment_data(
    pa: usize,
    page_va: usize,
    seg_va: usize,
    seg_filesz: usize,
    seg_offset: usize,
    elf_bytes: &[u8],
) {
    let page_end = page_va + PAGE_SIZE;
    let seg_data_end = seg_va + seg_filesz;

    let copy_start = page_va.max(seg_va);
    let copy_end = page_end.min(seg_data_end);
    if copy_start >= copy_end {
        return;
    }

    let offset_in_page = copy_start - page_va;
    let copy_len = copy_end - copy_start;
    let file_off = seg_offset + (copy_start - seg_va);

    if file_off + copy_len <= elf_bytes.len() {
        unsafe {
            core::ptr::copy_nonoverlapping(
                elf_bytes.as_ptr().add(file_off),
                (pa + offset_in_page) as *mut u8,
                copy_len,
            );
        }
    }
}

/// Zero the BSS portion of a page.
fn zero_bss(pa: usize, page_va: usize, data_end: usize, seg_end: usize) {
    let page_end = page_va + PAGE_SIZE;
    let bss_start = page_va.max(data_end);
    let bss_finish = page_end.min(seg_end);
    if bss_start < bss_finish {
        let offset = bss_start - page_va;
        let len = bss_finish - bss_start;
        unsafe {
            core::ptr::write_bytes((pa + offset) as *mut u8, 0, len);
        }
    }
}

// ---------------------------------------------------------------------------
// Low-level API — load an ELF from a byte slice
// ---------------------------------------------------------------------------

/// Result of loading an ELF binary into an address space.
pub struct LoadedElf {
    /// Entry-point virtual address.
    pub entry: usize,
    /// First byte past the highest-mapped data VA (candidate for `brk`).
    pub brk: usize,
    /// Virtual address of the ELF program headers in memory (AT_PHDR).
    pub phdr_addr: usize,
    /// Size of each program header entry (AT_PHENT).
    pub phent_size: u16,
    /// Number of program header entries (AT_PHNUM).
    pub phnum: u16,
}

/// Parse an ELF binary and map its PT_LOAD segments into `pt`.
///
/// Each segment page gets a freshly-allocated physical page, segment data is
/// copied from `elf_bytes`, BSS is zeroed, and the page is mapped with
/// user-mode permissions derived from the program header flags.
///
/// Any gaps between consecutive PT_LOAD segments (e.g. alignment padding
/// inserted by the linker) are filled with anonymous zero pages so that the
/// entire VA range is covered.  This prevents translation faults when musl's
/// startup code accesses globals whose page falls in such a gap.
///
/// Returns the entry point and suggested `brk`.
pub fn load_elf_bytes(pt: &mut PageTable, elf_bytes: &[u8]) -> Result<LoadedElf, &'static str> {
    let elf = crate::elf::parse_elf(elf_bytes)?;
    if crate::elf::interpreter_path(&elf)?.is_some() {
        return Err("ELF requires an interpreter");
    }
    load_elf(pt, &elf, 0, true)
}

impl LoadedElf {
    pub(crate) fn set_bootinfo(&self, info: &mut BootInfo) {
        info.program_entry = self.entry as u64;
        info.brk = self.brk as u64;
        info.phdr_addr = self.phdr_addr as u64;
        info.phent_size = self.phent_size as u64;
        info.phnum = self.phnum as u64;
    }
}

pub(crate) fn load_exec_elf(
    pt: &mut PageTable,
    elf: &xmas_elf::ElfFile<'_>,
    bootinfo: &mut BootInfo,
    interpreter: bool,
) -> Result<(), &'static str> {
    const PIE_BASE: usize = 0x2000_0000;
    const INTERPRETER_BASE: usize = 0x6000_0000;

    let pie = elf.header.pt2.type_().as_type() == ElfType::SharedObject;
    let needs_interp = crate::elf::interpreter_path(elf)?.is_some();
    if interpreter && (!pie || needs_interp) {
        return Err("Invalid dynamic interpreter");
    }
    let base = if interpreter {
        INTERPRETER_BASE
    } else if pie {
        PIE_BASE
    } else {
        0
    };
    let loaded = load_elf(pt, elf, base, !needs_interp && !interpreter)?;
    if interpreter {
        bootinfo.interpreter_base = base as u64;
        bootinfo.interpreter_entry = loaded.entry as u64;
    } else {
        if needs_interp && loaded.phdr_addr == 0 {
            return Err("Dynamic executable must map its program headers");
        }
        loaded.set_bootinfo(bootinfo);
    }
    Ok(())
}

fn load_elf(
    pt: &mut PageTable,
    elf: &xmas_elf::ElfFile<'_>,
    base: usize,
    static_startup: bool,
) -> Result<LoadedElf, &'static str> {
    let header = elf.header.pt2;
    let entry = base.checked_add(header.entry_point() as usize)
        .filter(|&entry| is_user_address(entry))
        .ok_or("ELF entry outside user address space")?;
    let phoff = header.ph_offset() as usize;
    let phent_size = header.ph_entry_size();
    let phnum = header.ph_count();
    let phend = phoff + usize::from(phent_size) * usize::from(phnum);
    let mut phdr_addr = 0;
    let mut data_end = 0;
    let mut last_page_end = 0;
    let mut executable_entry = false;

    let mut segments: alloc::vec::Vec<_> = elf.program_iter()
        .filter(|ph| ph.get_type() == Ok(Type::Load) && ph.mem_size() != 0)
        .collect();
    segments.sort_unstable_by_key(|ph| ph.virtual_addr());

    for ph in segments {
        let vaddr = base.checked_add(ph.virtual_addr() as usize)
            .ok_or("ELF segment address overflow")?;
        let memsz = ph.mem_size() as usize;
        let filesz = ph.file_size() as usize;
        let offset = ph.offset() as usize;
        let seg_end = vaddr.checked_add(memsz).ok_or("ELF segment address overflow")?;
        let file_end = offset.checked_add(filesz).ok_or("ELF segment offset overflow")?;
        let align = ph.align() as usize;
        if filesz > memsz || file_end > elf.input.len()
            || !is_user_address(vaddr) || !is_user_address(seg_end - 1)
            || (align > 1 && (!align.is_power_of_two() || vaddr % align != offset % align))
            || vaddr % PAGE_SIZE != offset % PAGE_SIZE
        {
            return Err("Invalid ELF segment");
        }
        data_end = data_end.max(seg_end);
        executable_entry |= ph.flags().is_execute() && (vaddr..seg_end).contains(&entry);
        if offset <= phoff && phend <= file_end {
            phdr_addr = vaddr + phoff - offset;
        }

        let start_page = page_align_down(vaddr);
        let end_page = page_align_up(seg_end);
        // Preserve the static libc startup layout, including its alignment gaps.
        if static_startup && last_page_end != 0 && start_page > last_page_end {
            let flags = MapFlags(MapFlags::READ | MapFlags::WRITE | MapFlags::USER);
            let count = (start_page - last_page_end) / PAGE_SIZE;
            map_user_pages_anon(pt, last_page_end, count, flags)?;
        }
        let flags = if static_startup {
            elf_flags_to_mapf(ph.flags())
        } else {
            let mut flags = MapFlags(MapFlags::USER);
            if ph.flags().is_read() { flags.0 |= MapFlags::READ; }
            if ph.flags().is_write() { flags.0 |= MapFlags::WRITE; }
            if ph.flags().is_execute() { flags.0 |= MapFlags::EXEC; }
            flags
        };
        for va in (start_page..end_page).step_by(PAGE_SIZE) {
            let vpn = VirtPageNum::from(va >> 12);
            let pa = if va < last_page_end {
                let page = pt.find_pte(vpn).filter(|pte| pte.is_valid())
                    .ok_or("Invalid overlapping ELF segment")?;
                let pa = page.ppn().0 << 12;
                let mut permissions = page.flags();
                permissions.insert(flags.to_pte_flags().bits);
                pt.remap(vpn, permissions);
                pa
            } else {
                let pa = alloc_page().ok_or("OOM loading ELF segment")?;
                unsafe { core::ptr::write_bytes(pa as *mut u8, 0, PAGE_SIZE); }
                map_user_page(pt, va, pa, flags)?;
                pa
            };
            copy_segment_data(pa, va, vaddr, filesz, offset, elf.input);
            zero_bss(pa, va, vaddr + filesz, seg_end);
        }
        last_page_end = last_page_end.max(end_page);
    }
    if !executable_entry {
        return Err("ELF entry is outside an executable segment");
    }

    let brk = page_align_up(data_end);
    if static_startup {
        // Preserve the TLS image of statically linked musl programs.
        let mut tls_memsz = 0;
        for ph in elf.program_iter().filter(|ph| ph.get_type() == Ok(Type::Tls)) {
            tls_memsz = tls_memsz.max(ph.mem_size() as usize);
            let va = base.checked_add(ph.virtual_addr() as usize).ok_or("ELF TLS address overflow")?;
            let size = ph.file_size() as usize;
            let end = va.checked_add(size).ok_or("ELF TLS address overflow")?;
            let offset = ph.offset() as usize;
            if size == 0 {
                continue;
            }
            if !is_user_address(va) || !is_user_address(end - 1)
                || !offset.checked_add(size).is_some_and(|end| end <= elf.input.len())
            {
                return Err("Invalid ELF TLS segment");
            }
            for page_va in (page_align_down(va)..page_align_up(end)).step_by(PAGE_SIZE) {
                let vpn = VirtPageNum::from(page_va >> 12);
                if let Some(pte) = pt.find_pte(vpn).filter(|pte| pte.is_valid()) {
                    copy_segment_data(pte.ppn().0 << 12, page_va, va, size, offset, elf.input);
                }
            }
        }
        let flags = MapFlags(MapFlags::READ | MapFlags::WRITE | MapFlags::USER);
        let pages = if tls_memsz > 0 {
            tls_memsz.checked_add(0x200).ok_or("ELF TLS size overflow")?.div_ceil(PAGE_SIZE)
        } else {
            4
        };
        map_user_pages_anon(pt, brk, pages, flags)?;
    }
    Ok(LoadedElf { entry, brk, phdr_addr, phent_size, phnum })
}

/// Map a dedicated zero-filled page for BootInfo at [`BOOTINFO_VA`].
pub fn map_bootinfo_page(pt: &mut PageTable) -> Result<(), &'static str> {
    let flags = MapFlags(MapFlags::READ | MapFlags::WRITE | MapFlags::USER);
    map_user_pages_anon(pt, page_align_down(BOOTINFO_VA), 1, flags)
}

/// Map anonymous user stack pages at the default location.
pub fn map_user_stack(pt: &mut PageTable) -> Result<(), &'static str> {
    let flags = MapFlags(MapFlags::READ | MapFlags::WRITE | MapFlags::USER);
    map_user_pages_anon(pt, USER_STACK_BOTTOM, USER_STACK_PAGES, flags)
}
/// Map anonymous user stack pages at a custom range.
pub fn map_user_stack_at(
    pt: &mut PageTable,
    stack_bottom: usize,
    pages: usize,
) -> Result<(), &'static str> {
    let flags = MapFlags(MapFlags::READ | MapFlags::WRITE | MapFlags::USER);
    map_user_pages_anon(pt, stack_bottom, pages, flags)
}

// ---------------------------------------------------------------------------
// Thread spawning
// ---------------------------------------------------------------------------

/// Kernel stack size in bytes (8 × 4 KiB pages = 32 KiB).
pub const KERNEL_STACK_SIZE: usize = 8 * PAGE_SIZE;

/// Spawn a user-mode thread at `entry` with the given user `stack_top`.
///
/// Allocates a kernel stack, builds the initial user context and `TaskContext`,
/// creates a kernel thread via `sche::create_thread`, and enqueues it.
///
/// Returns the new `ThreadId` on success.
pub fn spawn_user_thread(entry: usize, stack_top: usize) -> Result<sche::ThreadId, &'static str> {
    // Allocate kernel stack (physically contiguous and zeroed)
    let ks_base = crate::arch::base::mm::alloc_pages_contig(8)
        .ok_or("OOM for kernel stack")?;
    let ks_top = ks_base + KERNEL_STACK_SIZE;

    let ctx_addr = ks_top - 128; // TaskContext
    let tf_addr = user_context_address(ctx_addr);
    let initial_sp = stack_top - 16; // 16-byte alignment

    let user_context = new_user_context(entry, initial_sp, 0);
    unsafe { write_volatile(tf_addr as *mut _, user_context); }

    // Create kernel thread
    let tid = unsafe {
        sche::create_thread(
            128,        // default priority
            ks_base,
            ctx_addr,   // kernel_stack_top
            KERNEL_STACK_SIZE,
            0,          // ttbr0 (shares kernel page table)
            0,          // asid
        )
    }
    .map_err(|_| "Failed to create thread")?;

    // Build TaskContext on the kernel stack
    let tcb_addr = unsafe { sche::tcb_ptr(tid) } as usize;
    let ttbr1 = crate::arch::base::cpu::get_kernel_page_table_root();
    let ttbr0 = crate::arch::base::cpu::get_page_table_root();
    unsafe {
        write_volatile((ctx_addr + 0x00) as *mut usize, thread_trampoline_addr());
        write_volatile((ctx_addr + 0x08) as *mut usize, tcb_addr);
        write_volatile((ctx_addr + 0x10) as *mut usize, tf_addr); // x20 = tf_addr
        write_volatile((ctx_addr + 0x70) as *mut usize, ttbr1);
        write_volatile((ctx_addr + 0x78) as *mut usize, ttbr0);
    }

    // Enqueue
    let prio = sche::with_thread(tid, |t| t.effective_priority()).unwrap_or(128);
    sche::enqueue_ready(tid, prio).map_err(|_| "Failed to enqueue thread")?;

    Ok(tid)
}

/// Spawn a user-mode thread in a specific (isolated) address space.
///
/// Like `spawn_user_thread`, but uses the caller-supplied `ttbr0` and
/// `asid` instead of the shared kernel page table.
pub fn spawn_user_thread_in_as(
    entry: usize,
    stack_top: usize,
    ttbr0: usize,
    asid: usize,
) -> Result<sche::ThreadId, &'static str> {
    let ks_base = crate::arch::base::mm::alloc_pages_contig(8)
        .ok_or("OOM for kernel stack")?;
    let ks_top = ks_base + KERNEL_STACK_SIZE;

    let ctx_addr = ks_top - 128;
    let tf_addr = user_context_address(ctx_addr);
    let initial_sp = stack_top - 16;

    let user_context = new_user_context(entry, initial_sp, 0);
    unsafe { write_volatile(tf_addr as *mut _, user_context); }

    let tid = unsafe {
        sche::create_thread(128, ks_base, ctx_addr, KERNEL_STACK_SIZE, ttbr0 as usize, asid)
    }
    .map_err(|_| "Failed to create thread in AS")?;

    let tcb_addr = unsafe { sche::tcb_ptr(tid) } as usize;
    unsafe {
        write_volatile((ctx_addr + 0x00) as *mut usize, thread_trampoline_addr());
        write_volatile((ctx_addr + 0x08) as *mut usize, tcb_addr);
        write_volatile((ctx_addr + 0x10) as *mut usize, tf_addr); // x20 = tf_addr
        write_volatile((ctx_addr + 0x70) as *mut usize, 0usize);  // ttbr1 = 0
        write_volatile((ctx_addr + 0x78) as *mut usize, ttbr0);   // isolated page table
    }

    let prio = sche::with_thread(tid, |t| t.effective_priority()).unwrap_or(128);
    sche::enqueue_ready(tid, prio).map_err(|_| "Failed to enqueue thread")?;

    Ok(tid)
}

// ---------------------------------------------------------------------------
// High-level API — spawn a process from the filesystem
// ---------------------------------------------------------------------------

/// Full process-spawn pipeline: read ELF from `path` via `fs`, load segments
/// into the current page table, register VMA metadata with `mm` (when
/// available), create the process record, and spawn the initial thread.
///
/// When `mm` is `None` the ELF is still loaded and mapped — only the VMA
/// bookkeeping step is skipped.
pub fn spawn_process(
    fs: &FsServer,
    mut mm: Option<&mut MmServer>,
    proc_table: &mut ProcessTable,
    _task_mgr: &TaskManager,
    parent_pid: ProcessId,
    path: &str,
) -> Result<ProcessId, &'static str> {
    // ------------------------------------------------------------------
    // 1. Read ELF from file system
    // ------------------------------------------------------------------
    let parent_u32 = parent_pid.index() as u32;
    let fd = fs
        .open(parent_u32, path, OpenFlags::O_RDONLY, 0)
        .map_err(|_| "Failed to open ELF file")?;

    let stat = fs
        .fstat(parent_u32, fd)
        .map_err(|_| "Failed to stat ELF file")?;

    let elf_data = fs
        .read(parent_u32, fd, stat.size as usize)
        .map_err(|_| "Failed to read ELF")?;

    fs.close(parent_u32, fd).ok();

    // ------------------------------------------------------------------
    // 2. Parse ELF and compute region boundaries
    // ------------------------------------------------------------------
    let elf = crate::elf::parse_elf(&elf_data)?;
    let entry = elf.header.pt2.entry_point() as usize;

    let mut code_start = usize::MAX;
    let mut code_end = 0usize;
    let mut data_start = usize::MAX;
    let mut data_end = 0usize;

    for ph in elf.program_iter() {
        if ph.get_type() != Ok(Type::Load) {
            continue;
        }
        let vaddr = ph.virtual_addr() as usize;
        let memsz = ph.mem_size() as usize;
        let seg_end = vaddr + memsz;
        let is_exec = ph.flags().is_execute();

        if is_exec {
            code_start = code_start.min(vaddr);
            code_end = code_end.max(seg_end);
        } else {
            data_start = data_start.min(vaddr);
            data_end = data_end.max(seg_end);
        }
    }

    let code_start = if code_start == usize::MAX { 0 } else { page_align_down(code_start) };
    let code_end = page_align_up(code_end);
    let data_start = if data_start == usize::MAX { code_end } else { page_align_down(data_start) };
    let data_end = page_align_up(data_end);
    let heap_start = page_align_up(data_end);

    // ------------------------------------------------------------------
    // 3. Load ELF segments and map stack into the current page table
    // ------------------------------------------------------------------
    let l0_pa = *crate::KERNEL_L0_PA.lock();
    let mut pt = PageTable::from_token(l0_pa);

    let loaded = load_elf_bytes(&mut pt, &elf_data)?;
    map_user_stack(&mut pt)?;

    crate::arch::base::cpu::set_page_table_root(l0_pa);

    assert_eq!(loaded.entry, entry, "ELF entry mismatch");

    // ------------------------------------------------------------------
    // 4. Register VMAs with MmServer (metadata for future lazy faults)
    // ------------------------------------------------------------------
    let asid = if let Some(ref mut mm_srv) = mm {
        // Register with MmServer so it knows about this process's regions.
        // Actual pages are already loaded above; MmServer VMA metadata
        // enables lazy page-fault handling when a separate address space
        // is used in the future.
        let pid_u32: u32 = ProcessId::NULL.into();
        mm_srv
            .register_process(pid_u32, crate::kernel::bmm::AddressSpaceId(0))
            .map_err(|_| "Failed to register with MM")?;

        mm_srv
            .init_process_vma(
                pid_u32,
                code_start,
                code_end,
                data_start,
                data_end,
                USER_STACK_BOTTOM,
                USER_STACK_TOP,
                heap_start,
            )
            .map_err(|_| "Failed to init VMAs")?;

        0usize
    } else {
        0usize
    };

    // ------------------------------------------------------------------
    // 5. Register process in the process table
    // ------------------------------------------------------------------
    let proc_info = ProcessInfo::new(
        ProcessId::NULL, // placeholder, insert will assign the real one
        path.as_bytes(),
        ProcessPriority::DEFAULT,
        crate::kernel::bmm::AddressSpaceId(asid),
        parent_pid,
    );
    let child_pid = proc_table
        .insert(proc_info)
        .map_err(|_| "Process table full")?;

    // ------------------------------------------------------------------
    // 6. Spawn the initial user thread
    // ------------------------------------------------------------------
    let tid = spawn_user_thread(entry, USER_STACK_TOP)?;

    // Attach thread to process
    let proc_ref = proc_table
        .get_mut(child_pid)
        .ok_or("Process vanished after insert")?;
    proc_ref.add_thread(TaskId(tid)).map_err(|_| "Thread list full")?;

    Ok(child_pid)
}
