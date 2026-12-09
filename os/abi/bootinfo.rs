//! Process startup data exchanged between the kernel and liblinux.

#[repr(C)]
pub(crate) struct BootInfo {
    // Keep the prefix stable for native programs that use the startup page.
    pub program_entry: u64,
    pub stack_top: u64,
    pub brk: u64,
    pub phdr_addr: u64,
    pub phent_size: u64,
    pub phnum: u64,
    pub argc: u64,
    pub argv_buf: [u8; 2048],
    pub cwd: [u8; 256],
    pub interpreter_entry: u64,
    pub interpreter_base: u64,
    pub exec_path: [u8; 256],
    pub env_size: usize,
    pub env: [u8; 1400],
    pub signal_mask: u64,
    pub pending_signals: u64,
    pub ignored_signals: u64,
}

impl BootInfo {
    pub fn new(stack_top: usize) -> Self {
        Self {
            program_entry: 0,
            stack_top: stack_top as u64,
            brk: 0,
            phdr_addr: 0,
            phent_size: 0,
            phnum: 0,
            argc: 0,
            argv_buf: [0; 2048],
            cwd: [0; 256],
            interpreter_entry: 0,
            interpreter_base: 0,
            exec_path: [0; 256],
            env_size: 0,
            env: [0; 1400],
            signal_mask: 0,
            pending_signals: 0,
            ignored_signals: 0,
        }
    }
}

const _: () = assert!(core::mem::size_of::<BootInfo>() <= 4096);
const _: () = assert!(core::mem::offset_of!(BootInfo, cwd) == 2104);
