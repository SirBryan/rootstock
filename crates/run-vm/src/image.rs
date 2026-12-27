//! From the linker's ELF file to the flat one that a VMM loads.
use crate::Error;
use std::mem::offset_of;

const EXECUTABLE: [u8; 6] = *b"\x7fELF\x02\x01";
const LOAD: u32 = 1;

/// The monitor's file, as `abi::ImageHeader` describes it, from the monitor as it was linked: its
/// loaded parts at their offsets from 0, and a filled-in header.
///
/// # Errors
/// The input isn't a 64-bit ELF file linked at 0 with the monitor's own start.
pub fn flat(elf: &[u8]) -> Result<Vec<u8>, Error> {
    let bad = || Error::new("the monitor's ELF file is cut short or malformed");
    let bytes = |at: usize, len: usize| elf.get(at..at.checked_add(len)?);
    let half = |at: usize| {
        Some(usize::from(u16::from_le_bytes(
            bytes(at, 2)?.try_into().ok()?,
        )))
    };
    let word = |at: usize| Some(u32::from_le_bytes(bytes(at, 4)?.try_into().ok()?));
    let long = |at: usize| usize::try_from(u64::from_le_bytes(bytes(at, 8)?.try_into().ok()?)).ok();
    if !elf.starts_with(&EXECUTABLE) {
        return Err(Error::new("the monitor isn't a 64-bit ELF file"));
    }
    let (table, size, count) = (
        long(32).ok_or_else(bad)?,
        half(54).ok_or_else(bad)?,
        half(56).ok_or_else(bad)?,
    );
    let mut image = Vec::new();
    let mut memory = 0;
    for at in (0..count).map(|n| table + n * size) {
        if word(at).ok_or_else(bad)? != LOAD {
            continue;
        }
        let [offset, address, in_file, in_memory] = [8, 16, 32, 40].map(|field| long(at + field));
        let (offset, address) = (offset.ok_or_else(bad)?, address.ok_or_else(bad)?);
        let (in_file, in_memory) = (in_file.ok_or_else(bad)?, in_memory.ok_or_else(bad)?);
        if address < image.len() {
            return Err(Error::new(
                "the monitor's parts overlap or are out of order",
            ));
        }
        if in_file > 0 {
            image.resize(address, 0);
            image.extend_from_slice(bytes(offset, in_file).ok_or_else(bad)?);
        }
        memory = memory.max(address + in_memory);
    }
    let [magic, version, last] = [
        offset_of!(abi::ImageHeader, magic),
        offset_of!(abi::ImageHeader, version),
        offset_of!(abi::ImageHeader, memory),
    ];
    let is_empty = |bytes: &[u8]| bytes.iter().all(|byte| *byte == 0);
    if image.len() < size_of::<abi::ImageHeader>()
        || !is_empty(&image[magic..version])
        || !is_empty(&image[last..size_of::<abi::ImageHeader>()])
    {
        return Err(Error::new(
            "the monitor's file doesn't begin with room for a header",
        ));
    }
    let mut put = |at: usize, value: &[u8]| image[at..at + value.len()].copy_from_slice(value);
    // The version and what it can use are the monitor's own words, as it may be of another time than this.
    put(magic, &abi::MAGIC.to_le_bytes());
    let memory = memory.next_multiple_of(4096) as u64;
    put(offset_of!(abi::ImageHeader, memory), &memory.to_le_bytes());
    Ok(image)
}
