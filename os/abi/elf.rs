//! ELF metadata shared by the executable loader and liblinux's execve.

use xmas_elf::header::Type as ElfType;
use xmas_elf::program::Type;
use xmas_elf::ElfFile;

pub(crate) fn parse_elf(bytes: &[u8]) -> Result<ElfFile<'_>, &'static str> {
    #[cfg(target_arch = "aarch64")]
    const MACHINE: u16 = 183;
    #[cfg(target_arch = "riscv64")]
    const MACHINE: u16 = 243;
    #[cfg(target_arch = "loongarch64")]
    const MACHINE: u16 = 258;

    if bytes.len() < 64
        || bytes[4..7] != [2, 1, 1] // ELF64, little-endian, version 1
        || u16::from_le_bytes([bytes[18], bytes[19]]) != MACHINE
    {
        return Err("Unsupported ELF format");
    }
    let elf = ElfFile::new(bytes)?;
    let header = elf.header.pt2;
    let phoff = header.ph_offset() as usize;
    let phnum = header.ph_count() as usize;
    if !matches!(header.type_().as_type(), ElfType::Executable | ElfType::SharedObject)
        || header.ph_entry_size() != 56
        || phoff < 64
        || phoff % 8 != 0
        || phnum == 0
        || !phoff.checked_add(phnum * 56).is_some_and(|end| end <= bytes.len())
    {
        return Err("Invalid ELF program headers");
    }
    Ok(elf)
}

pub(crate) fn interpreter_path<'a>(elf: &ElfFile<'a>) -> Result<Option<&'a str>, &'static str> {
    let mut interpreter = None;
    for header in elf.program_iter().filter(|ph| ph.get_type() == Ok(Type::Interp)) {
        let offset = header.offset() as usize;
        let size = header.file_size() as usize;
        let path = offset.checked_add(size)
            .and_then(|end| elf.input.get(offset..end))
            .and_then(|bytes| bytes.strip_suffix(&[0]))
            .ok_or("Invalid PT_INTERP range")?;
        if interpreter.is_some() || !path.starts_with(b"/") || path.contains(&0) {
            return Err("Invalid PT_INTERP path");
        }
        interpreter = Some(core::str::from_utf8(path).map_err(|_| "Invalid PT_INTERP path")?);
    }
    Ok(interpreter)
}
