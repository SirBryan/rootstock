//! The names of functions, from the symbol tables of ELF files.

use std::fs;

/// The functions of a file, by their addresses in it.
pub(crate) struct Names(Vec<(u64, u64, String)>);

impl Names {
    /// None, where the file has no symbols or is none of these.
    pub(crate) fn of(file: &str) -> Names {
        let read = fs::read(file).unwrap_or_default();
        let mut names = functions(&read).unwrap_or_default();
        names.sort();
        Names(names)
    }

    /// The function around an address.
    pub(crate) fn at(&self, address: u64) -> Option<&str> {
        let after = self.0.partition_point(|(start, ..)| *start <= address);
        let (start, size, name) = self.0.get(after.checked_sub(1)?)?;
        /// Assembly often has no sizes, and is short.
        const ASSEMBLY: u64 = 4096;
        let size = if *size == 0 { ASSEMBLY } else { *size };
        (address - start < size).then_some(name)
    }
}

fn number(file: &[u8], at: u64, bytes: usize) -> Option<u64> {
    let at = usize::try_from(at).ok()?;
    let mut whole = [0; 8];
    whole[..bytes].copy_from_slice(file.get(at..at.checked_add(bytes)?)?);
    Some(u64::from_le_bytes(whole))
}

/// By the ELF specification: the section headers lead to the symbols, and those to their names.
fn functions(file: &[u8]) -> Option<Vec<(u64, u64, String)>> {
    const SYMBOLS: u64 = 2;
    const SYMBOL: u64 = 24;
    const FUNCTION: u64 = 2;
    let long = |at| number(file, at, 8);
    let (sections, size, count) = (long(40)?, number(file, 58, 2)?, number(file, 60, 2)?);
    let mut all = Vec::new();
    for section in (0..count).map(|n| sections + n * size) {
        if number(file, section + 4, 4)? != SYMBOLS {
            continue;
        }
        let names = long(sections + number(file, section + 40, 4)? * size + 24)?;
        let (from, length) = (long(section + 24)?, long(section + 32)?);
        for symbol in (0..length / SYMBOL).map(|n| from + n * SYMBOL) {
            if number(file, symbol + 4, 1)? & 15 != FUNCTION {
                continue;
            }
            let start = usize::try_from(names + number(file, symbol, 4)?).ok()?;
            let name = file.get(start..)?.split(|&byte| byte == 0).next()?;
            let name = String::from_utf8_lossy(name).into_owned();
            all.push((long(symbol + 8)?, long(symbol + 16)?, name));
        }
    }
    Some(all)
}
