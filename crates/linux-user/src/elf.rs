//! An arm64 program's file: what of it goes where in memory. The file is not trusted.

use std::fmt;
use std::ops::Range;

use crate::memory::{ADDRESS_LIMIT, PageSize, Rights};

const HEADER_SIZE: usize = 64;
/// The size of a program header.
pub(crate) const PROGRAM_HEADER_SIZE: u16 = 56;

const CLASS_64: u8 = 2;
const LITTLE_ENDIAN: u8 = 1;
const VERSION: u8 = 1;
const EXEC: u16 = 2;
const DYN: u16 = 3;
const AARCH64: u16 = 183;

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_GNU_STACK: u32 = 0x6474_e551;

const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

/// A static program, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// The address of its first instruction.
    pub entry: u64,
    /// The address its program headers get, if a segment holds them.
    pub headers: Option<u64>,
    /// How many program headers there are.
    pub header_count: u16,
    /// What to map, by rising address, no two on one page. There is at least one.
    pub segments: Vec<Segment>,
    /// It may run at any multiple of this, and its addresses count from 0. Without it, it runs at the
    /// addresses it names and nowhere else.
    pub movable: Option<u64>,
    /// It asks for a stack it can run code on.
    pub stack_executable: bool,
}

/// A part of a program that gets memory of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// The addresses it takes. They need not start or end with a page.
    pub range: Range<u64>,
    /// The bytes of the file it starts with; zeros follow. Never more than the range takes.
    pub file: Range<usize>,
    /// What the program may do with it.
    pub rights: Rights,
}

/// Why a file isn't a program this crate can load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfError {
    /// The file ends inside the ELF header, or isn't an ELF file.
    NotElf,
    /// An ELF file, but not of 64-bit little-endian arm64 code.
    NotArm64,
    /// Neither an executable nor position-independent; the type it has.
    NotProgram(u16),
    /// It wants a dynamic linker.
    Dynamic,
    /// Its program headers have another size than ELF's, or don't lie in the file.
    Headers,
    /// No segment is to be loaded.
    Empty,
    /// The program header with this number names bytes outside the file, more of them than the
    /// memory it asks for, addresses no program can have, or an alignment that isn't a power of two.
    Segment(usize),
    /// The segment of this program header isn't above the one before it, or begins on its last page.
    Order(usize),
    /// The first instruction, at this address, is outside every executable segment.
    Entry(u64),
}

impl fmt::Display for ElfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElfError::NotElf => write!(f, "not an ELF file"),
            ElfError::NotArm64 => write!(f, "not a 64-bit little-endian arm64 ELF file"),
            ElfError::NotProgram(kind) => write!(f, "an ELF file of type {kind}, not a program"),
            ElfError::Dynamic => write!(f, "needs a dynamic linker; only static programs run"),
            ElfError::Headers => write!(f, "the program headers are malformed or cut off"),
            ElfError::Empty => write!(f, "has no segment to load"),
            ElfError::Segment(n) => write!(f, "program header {n} has impossible sizes"),
            ElfError::Order(n) => write!(
                f,
                "the segment of program header {n} is not above the one before it, on a page of \
                 its own"
            ),
            ElfError::Entry(at) => write!(f, "the entry address {at:#x} is not in its code"),
        }
    }
}

impl std::error::Error for ElfError {}

impl Image {
    /// Reads the headers of `file`.
    ///
    /// # Errors
    /// It isn't a static arm64 program, or it is malformed.
    pub fn parse(file: &[u8], page: PageSize) -> Result<Image, ElfError> {
        let header = file.get(..HEADER_SIZE).ok_or(ElfError::NotElf)?;
        let half = |at| u16::from_le_bytes(array(header, at));
        if !header.starts_with(b"\x7fELF") {
            return Err(ElfError::NotElf);
        }
        if header[4..7] != [CLASS_64, LITTLE_ENDIAN, VERSION] || half(18) != AARCH64 {
            return Err(ElfError::NotArm64);
        }
        let kind = half(16);
        if kind != EXEC && kind != DYN {
            return Err(ElfError::NotProgram(kind));
        }
        let entry = u64::from_le_bytes(array(header, 24));
        let table_offset = u64::from_le_bytes(array(header, 32));
        let header_count = half(56);
        if half(54) != PROGRAM_HEADER_SIZE {
            return Err(ElfError::Headers);
        }
        let table_size = u64::from(header_count) * u64::from(PROGRAM_HEADER_SIZE);
        let table = part(file, table_offset, table_size).ok_or(ElfError::Headers)?;

        let mut image = Image {
            entry,
            headers: None,
            header_count,
            segments: Vec::new(),
            movable: (kind == DYN).then_some(page.bytes()),
            stack_executable: false,
        };
        let mut free_from = 0;
        for (n, raw) in file[table.clone()]
            .chunks_exact(usize::from(PROGRAM_HEADER_SIZE))
            .enumerate()
        {
            let word = |at| u32::from_le_bytes(array(raw, at));
            let long = |at| u64::from_le_bytes(array(raw, at));
            let flags = word(4);
            match word(0) {
                PT_INTERP => return Err(ElfError::Dynamic),
                PT_GNU_STACK => image.stack_executable = flags & PF_X != 0,
                PT_LOAD if long(40) != 0 => {
                    let (offset, address, file_size, size) =
                        (long(8), long(16), long(32), long(40));
                    let align = long(48).max(1);
                    let bytes = part(file, offset, file_size).ok_or(ElfError::Segment(n))?;
                    let end = address
                        .checked_add(size)
                        .filter(|&end| end <= ADDRESS_LIMIT)
                        .ok_or(ElfError::Segment(n))?;
                    if file_size > size || !align.is_power_of_two() {
                        return Err(ElfError::Segment(n));
                    }
                    if page.floor(address) < free_from {
                        return Err(ElfError::Order(n));
                    }
                    free_from = page.ceil(end).ok_or(ElfError::Segment(n))?;
                    // `end` is below 2^47 and holds the file's part, so this can't overflow.
                    if bytes.start <= table.start && table.end <= bytes.end {
                        image.headers = Some(address + (table_offset - offset));
                    }
                    image.movable = image.movable.map(|most| most.max(align));
                    image.segments.push(Segment {
                        range: address..end,
                        file: bytes,
                        rights: Rights::new(
                            flags & PF_R != 0,
                            flags & PF_W != 0,
                            flags & PF_X != 0,
                        ),
                    });
                }
                _ => {}
            }
        }
        if image.segments.is_empty() {
            return Err(ElfError::Empty);
        }
        if !image
            .segments
            .iter()
            .any(|s| s.rights.execute && s.range.contains(&entry))
        {
            return Err(ElfError::Entry(entry));
        }
        Ok(image)
    }

    /// The end of its last segment.
    pub(crate) fn end(&self) -> u64 {
        self.segments.last().map_or(0, |last| last.range.end)
    }

    /// The same program, `by` bytes further up. The caller has checked that its end stays below the
    /// address limit.
    pub(crate) fn moved(mut self, by: u64) -> Image {
        self.entry += by;
        self.headers = self.headers.map(|at| at + by);
        for segment in &mut self.segments {
            segment.range.start += by;
            segment.range.end += by;
        }
        self
    }
}

/// `N` bytes at `at`, for a constant `at` inside a slice of a known size.
fn array<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    std::array::from_fn(|i| bytes[at + i])
}

/// The bytes `offset..offset + size` of the file, if it has them.
fn part(file: &[u8], offset: u64, size: u64) -> Option<Range<usize>> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(usize::try_from(size).ok()?)?;
    (end <= file.len()).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{DYN, EXEC, Header, elf, two_segments};

    const BASE: u64 = 0x40_0000;

    fn parse(file: &[u8]) -> Result<Image, ElfError> {
        Image::parse(file, PageSize::K16)
    }

    /// The error for the good program with one of its two headers changed.
    fn error_with(n: usize, change: impl Fn(&mut Header)) -> ElfError {
        let mut headers = two_segments(BASE);
        change(&mut headers[n]);
        parse(&elf(EXEC, BASE + 0x200, &headers)).unwrap_err()
    }

    #[test]
    fn segments_keep_their_addresses_bytes_and_rights() {
        let image = parse(&elf(EXEC, BASE + 0x200, &two_segments(BASE))).unwrap();
        let expected = Image {
            entry: BASE + 0x200,
            headers: Some(BASE + 64),
            header_count: 2,
            segments: vec![
                Segment {
                    range: BASE..BASE + 0x1000,
                    file: 0..0x1000,
                    rights: Rights::new(true, false, true),
                },
                Segment {
                    range: BASE + 0x1_1100..BASE + 0x1_5000,
                    file: 0x1100..0x1300,
                    rights: Rights::READ_WRITE,
                },
            ],
            movable: None,
            stack_executable: false,
        };
        assert_eq!(image, expected);
    }

    #[test]
    fn a_static_pie_moves_by_the_largest_alignment_it_asks_for() {
        let image = parse(&elf(DYN, 0x200, &two_segments(0))).unwrap();
        assert_eq!(image.movable, Some(0x1_0000));
        let moved = image.moved(0x5_0000);
        assert_eq!((moved.entry, moved.headers), (0x5_0200, Some(0x5_0040)));
        assert_eq!(moved.segments[1].range, 0x6_1100..0x6_5000);

        let [mut code, mut data] = two_segments(0);
        (code.align, data.align) = (0, 0x1000);
        let image = parse(&elf(DYN, 0x200, &[code, data])).unwrap();
        assert_eq!(image.movable, Some(0x4000), "never less than a page");
    }

    #[test]
    fn headers_outside_every_segment_have_no_address() {
        let [mut code, _] = two_segments(BASE);
        code.offset = 0x100;
        assert_eq!(parse(&elf(EXEC, BASE, &[code])).unwrap().headers, None);
    }

    #[test]
    fn the_stack_is_executable_only_when_asked() {
        for (flags, executable) in [(6, false), (7, true)] {
            let [code, data] = two_segments(BASE);
            let stack = Header {
                kind: PT_GNU_STACK,
                flags,
                ..code
            };
            let image = parse(&elf(EXEC, BASE, &[code, data, stack])).unwrap();
            assert_eq!(image.stack_executable, executable);
        }
    }

    #[test]
    fn a_file_for_another_machine_is_refused() {
        let good = elf(EXEC, BASE, &two_segments(BASE));
        for (at, value, error) in [
            (0, 0, ElfError::NotElf),
            (4, 1, ElfError::NotArm64),
            (5, 2, ElfError::NotArm64),
            (6, 0, ElfError::NotArm64),
            (18, 62, ElfError::NotArm64),
            (16, 1, ElfError::NotProgram(1)),
            (54, 32, ElfError::Headers),
            (56, 0, ElfError::Empty),
        ] {
            let mut file = good.clone();
            file[at] = value;
            assert_eq!(parse(&file), Err(error), "byte {at}");
        }
    }

    #[test]
    fn a_program_for_a_dynamic_linker_is_refused() {
        assert_eq!(error_with(1, |h| h.kind = PT_INTERP), ElfError::Dynamic);
    }

    #[test]
    fn impossible_segments_are_refused() {
        let bad = ElfError::Segment(1);
        assert_eq!(error_with(1, |h| h.offset = u64::MAX), bad);
        assert_eq!(error_with(1, |h| h.offset = 0x1200), bad);
        assert_eq!(error_with(1, |h| h.file_size = u64::MAX), bad);
        assert_eq!(error_with(1, |h| h.size = 0x1ff), bad);
        assert_eq!(error_with(1, |h| h.size = u64::MAX), bad);
        assert_eq!(error_with(1, |h| h.address = ADDRESS_LIMIT), bad);
        assert_eq!(error_with(1, |h| h.align = 3), bad);
    }

    #[test]
    fn segments_that_share_a_page_or_go_down_are_refused() {
        assert_eq!(
            error_with(1, |h| h.address = BASE + 0x3fff),
            ElfError::Order(1)
        );
        assert_eq!(
            error_with(1, |h| h.address = BASE - 0x1_0000),
            ElfError::Order(1)
        );
    }

    #[test]
    fn an_entry_outside_the_code_is_refused() {
        for entry in [0, BASE + 0x1000, BASE + 0x1_1100] {
            let file = elf(EXEC, entry, &two_segments(BASE));
            assert_eq!(parse(&file), Err(ElfError::Entry(entry)));
        }
    }

    /// Whatever the bytes are, the answer is a value, and what it names is there.
    #[test]
    fn broken_files_never_panic() {
        let good = elf(DYN, 0x200, &two_segments(0));
        for length in 0..good.len() {
            let _ = parse(&good[..length]);
        }
        for at in 0..64 + 2 * 56 {
            for value in [0, 1, 0x7f, 0x80, 0xff] {
                let mut file = good.clone();
                file[at] = value;
                let Ok(image) = parse(&file) else { continue };
                for segment in image.segments {
                    assert!(segment.file.end <= file.len());
                    assert!(segment.file.len() as u64 <= segment.range.end - segment.range.start);
                    assert!(segment.range.end <= ADDRESS_LIMIT);
                }
            }
        }
    }
}
