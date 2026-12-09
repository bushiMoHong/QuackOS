//! Init process — loads `/bin/bash` + liblinux, spawns the liblinux user
//! thread, and enters the FsServer IPC loop.
//!
//! Phase 0 boot flow:
//!
//! 1. Mount ext4, load /bin/bash ELF, map segments into user space.
//! 2. Load liblinux ELF from embedded bytes, map into user space.
//! 3. Write BootInfo at a fixed user address (bash entry, stack, brk).
//! 4. Create a user-mode thread that runs liblinux.
//! 5. Boot thread becomes the FsServer IPC event loop.

use alloc::sync::Arc;

use crate::usr::drivers::VirtIOBlockDev;
use crate::usr::fs::dev::block_dev::BlockDevice;
use crate::usr::fs::ext4::fs::Ext4FileSystem;
use crate::usr::fs::ext4::inode::load_inode;
use crate::usr::fs::server::FsServer;
use crate::usr::fs::types::OpenFlags;
use crate::bootinfo::BootInfo;
use crate::print_uart;
use crate::print_uart_hex;

use crate::usr::proc::elf_loader::{
    load_elf_bytes, load_exec_elf, map_bootinfo_page, map_user_stack, spawn_user_thread_in_as,
    BOOTINFO_VA, USER_STACK_TOP,
};
use crate::kernel::bmm::{self, create_kernel_mapped_page_table};

// ---------------------------------------------------------------------------
// Embedded liblinux ELF (built by Makefile before the kernel)
// ---------------------------------------------------------------------------
#[cfg(target_arch = "aarch64")]
const LIBLINUX_ELF: &[u8] = include_bytes!("../../../liblinux/target/aarch64-unknown-none/release/liblinux");
#[cfg(target_arch = "riscv64")]
const LIBLINUX_ELF: &[u8] = include_bytes!("../../../liblinux/target/riscv64gc-unknown-none-elf/release/liblinux");
#[cfg(target_arch = "loongarch64")]
const LIBLINUX_ELF: &[u8] = include_bytes!("../../../liblinux/target/loongarch64-unknown-none/release/liblinux");

// ---------------------------------------------------------------------------
// VirtIO-blk MMIO base address (per-architecture)
// ---------------------------------------------------------------------------
#[cfg(target_arch = "aarch64")]
const VIRTIO_MMIO_BASE: usize = 0x0a000000;
#[cfg(target_arch = "riscv64")]
const VIRTIO_MMIO_BASE: usize = 0x10001000;
#[cfg(target_arch = "riscv64")]
const EXTERNAL_VIRTIO_MMIO_BASE: usize = 0x10002000;

// ---------------------------------------------------------------------------
// BootInfo — passed from kernel to liblinux
// ---------------------------------------------------------------------------

/// Shared with liblinux at process startup.
const BOOTINFO_ADDR: usize = BOOTINFO_VA;

// ---------------------------------------------------------------------------
// run_init
// ---------------------------------------------------------------------------

pub fn run_init() -> ! {
    print_uart("\n=== Init: starting Phase 0 bootstrap ===\n");

    // ------------------------------------------------------------------
    // 1. Create the virtio-blk device + mount ext4
    // ------------------------------------------------------------------
    let virtio_blk = VirtIOBlockDev::new(VIRTIO_MMIO_BASE)
        .expect("Failed to init virtio-blk");
    let block_device: Arc<dyn BlockDevice> = Arc::new(virtio_blk);

    print_uart("VirtIO block device ready\n");

    let ext4_fs = Ext4FileSystem::open(block_device.clone());
    let root_inode = load_inode(2, block_device.clone(), ext4_fs.clone());
    let fs = FsServer::new(root_inode);
    print_uart("Ext4 filesystem mounted\n");

    #[cfg(target_arch = "riscv64")]
    let fs = {
        let mut fs = fs;
        if let Ok(device) = VirtIOBlockDev::new(EXTERNAL_VIRTIO_MMIO_BASE) {
            match Ext4FileSystem::try_open(Arc::new(device)) {
                Ok(external) => match fs.mount_external_disk(external) {
                    Ok(()) => print_uart("External disk mounted at /dev/sdb\n"),
                    Err(_) => print_uart("Cannot mount external disk at /dev/sdb\n"),
                },
                Err(err) => {
                    print_uart("Cannot open external disk: ");
                    print_uart(err);
                    print_uart("\n");
                }
            }
        }
        fs
    };
    let fs = Arc::new(fs);

    // ------------------------------------------------------------------
    // 2. Create isolated page table and load liblinux ELF
    // ------------------------------------------------------------------
    let mut pt = create_kernel_mapped_page_table()
        .expect("Failed to create isolated page table");
    print_uart("Isolated page table created, loading liblinux from embedded ELF (");
    print_uart_hex(LIBLINUX_ELF.len() as u64);
    print_uart(" bytes)...\n");

    let liblinux = load_elf_bytes(&mut pt, LIBLINUX_ELF)
        .expect("Failed to load liblinux ELF");
    print_uart("liblinux entry: ");
    print_uart_hex(liblinux.entry as u64);
    print_uart(" brk: ");
    print_uart_hex(liblinux.brk as u64);
    print_uart("\n");

    // Store liblinux VA range so sys_exec can clone liblinux into new AS.
    // Find the start VA by scanning ELF program headers.
    {
        use xmas_elf::ElfFile;
        let elf = ElfFile::new(LIBLINUX_ELF).unwrap();
        let mut start = usize::MAX;
        let mut end = 0usize;
        for ph in elf.program_iter() {
            if let Ok(xmas_elf::program::Type::Load) = ph.get_type() {
                let va = ph.virtual_addr() as usize;
                let memsz = ph.mem_size() as usize;
                start = start.min(va);
                end = end.max(va + memsz);
            }
        }
        let start_page = start & !0xFFF;
        let end_page = (end + 0xFFF) & !0xFFF;
        crate::kernel::trap::native::store_liblinux_range(start_page, end_page, liblinux.entry);
        print_uart("liblinux range: ");
        print_uart_hex(start_page as u64);
        print_uart(" - ");
        print_uart_hex(end_page as u64);
        print_uart("\n");
    }

    // ------------------------------------------------------------------
    // 3. Read and load /bin/bash ELF
    // ------------------------------------------------------------------
    let fd = match fs.open(0, "/bin/bash", OpenFlags::O_RDONLY, 0) {
        Ok(fd) => {
            print_uart("open /bin/bash -> fd=");
            print_uart_hex(fd as u64);
            print_uart("\n");
            fd
        }
        Err(e) => {
            print_uart("open /bin/bash FAILED errno=");
            print_uart_hex(e as i64 as u64);
            print_uart("\n");
            panic!("open /bin/bash failed");
        }
    };
    let stat = fs.fstat(0, fd).expect("Failed to stat /bin/bash");
    print_uart("/bin/bash size: ");
    print_uart_hex(stat.size);
    print_uart("\n");

    let elf_data = fs.read(0, fd, stat.size as usize)
        .expect("Failed to read /bin/bash");
    fs.close(0, fd).ok();

    let mut bootinfo = BootInfo::new(USER_STACK_TOP);
    let elf = crate::elf::parse_elf(&elf_data).expect("Invalid bash ELF");
    let interpreter = crate::elf::interpreter_path(&elf)
        .expect("Invalid bash interpreter path")
        .map(alloc::string::String::from);
    load_exec_elf(&mut pt, &elf, &mut bootinfo, false).expect("Failed to load bash ELF");
    drop(elf_data);
    if let Some(path) = interpreter {
        let fd = fs.open(0, &path, OpenFlags::O_RDONLY, 0).expect("Failed to open bash interpreter");
        let stat = fs.fstat(0, fd).expect("Failed to stat bash interpreter");
        let data = fs.read(0, fd, stat.size as usize).expect("Failed to read bash interpreter");
        fs.close(0, fd).expect("Failed to close bash interpreter");
        let elf = crate::elf::parse_elf(&data).expect("Invalid bash interpreter ELF");
        load_exec_elf(&mut pt, &elf, &mut bootinfo, true).expect("Failed to load bash interpreter");
    }
    print_uart("bash entry: ");
    print_uart_hex(bootinfo.program_entry);
    print_uart(" brk: ");
    print_uart_hex(bootinfo.brk);
    print_uart("\n");


    // ------------------------------------------------------------------
    // 4. Map user stack
    // ------------------------------------------------------------------
    map_user_stack(&mut pt).expect("Failed to map initial user stack");
    print_uart("User stack mapped at ");
    print_uart_hex(USER_STACK_TOP as u64);
    print_uart("\n");

    // ------------------------------------------------------------------
    // 5. Write BootInfo for liblinux via physical address
    //    (the isolated PT holds the mapping, not the current shared PT)
    // ------------------------------------------------------------------
    use crate::arch::base::mm::VirtAddr;
    map_bootinfo_page(&mut pt).expect("Failed to map BootInfo");
    bootinfo.argc = 1;
    bootinfo.argv_buf[..9].copy_from_slice(b"/bin/bash");
    bootinfo.exec_path[..9].copy_from_slice(b"/bin/bash");
    bootinfo.cwd[0] = b'/';
    let env = b"PS1=$PWD \\$ \0PWD=/\0HOME=/\0";
    bootinfo.env[..env.len()].copy_from_slice(env);
    bootinfo.env_size = env.len();

    // Translate BOOTINFO_ADDR in the isolated PT to a physical address,
    // then write through the kernel identity mapping (phys == virt).
    let boot_pa = pt.translate_va_to_pa(VirtAddr::from(BOOTINFO_ADDR))
        .expect("BOOTINFO_ADDR not mapped in isolated AS");
    unsafe {
        core::ptr::write_volatile(boot_pa as *mut BootInfo, bootinfo);
    }
    crate::arch::base::cpu::memory_barrier();

    // Verify by reading back through the physical address
    let verify = unsafe { core::ptr::read_volatile(boot_pa as *const BootInfo) };
    print_uart("BootInfo written at PA=");
    print_uart_hex(boot_pa as u64);
    print_uart(" (VA=");
    print_uart_hex(BOOTINFO_ADDR as u64);
    print_uart(") entry=");
    print_uart_hex(verify.program_entry);
    print_uart(" stack=");
    print_uart_hex(verify.stack_top);
    print_uart(" brk=");
    print_uart_hex(verify.brk);
    print_uart("\n");

    // ------------------------------------------------------------------
    // 6. Register the isolated address space
    // ------------------------------------------------------------------
    let (asid, ttbr0) = bmm::register_page_table(pt)
        .expect("Failed to register page table");
    print_uart("Address space registered (asid=");
    print_uart_hex(asid.0 as u64);
    print_uart(" ttbr0=");
    print_uart_hex(ttbr0 as u64);
    print_uart(")\n");

    // Flush TLB so the isolated AS is ready
    unsafe {
        crate::arch::base::cpu::tlb_flush_all();
    }
    print_uart("TLB done\n");

    // ------------------------------------------------------------------
    // 7. Spawn liblinux in the isolated address space
    // ------------------------------------------------------------------
    let tid = spawn_user_thread_in_as(liblinux.entry, USER_STACK_TOP, ttbr0, asid.0)
        .expect("Failed to spawn liblinux thread");
    print_uart("liblinux thread spawned (tid=");
    print_uart_hex(tid.0 as u64);
    print_uart("), entering FsServer IPC loop\n");

    // ------------------------------------------------------------------
    // 8. Boot thread becomes the FsServer IPC event loop
    // ------------------------------------------------------------------
    Arc::clone(&fs).run_ipc_loop();
}
