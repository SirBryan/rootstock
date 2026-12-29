//! Putting a program into memory, and the stack it starts with.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::ops::Range;
use std::time::Duration;

use crate::elf::{ElfError, Image, PROGRAM_HEADER_SIZE};
use crate::memory::{Fault, Memory, PageSize, Refused, Rights};
use crate::os::{Entry, Errno, Os};
use crate::signals::Signals;
use crate::space::Space;

/// The size of the stack, which is Linux's default limit.
pub(crate) const STACK_SIZE: u64 = 8 << 20;
/// The user and group a program finds itself to be. The host's own are none of its business.
pub(crate) const USER: u64 = 1000;

/// The machine a program finds.
#[derive(Clone, Debug)]
pub struct Machine {
    /// The size of its pages.
    pub page: PageSize,
    /// The addresses for everything that isn't fixed by the program's file. The host keeps them for
    /// the guest alone, and what isn't mapped there faults.
    pub arena: Range<u64>,
    /// AT_HWCAP: the instructions a program may use, as arm64 Linux numbers them. Bit 11 (CPUID) says
    /// that it may also read the ID registers.
    pub hwcap: u64,
    /// AT_HWCAP2: the rest of them.
    pub hwcap2: u64,
}

/// A program to start.
#[derive(Clone, Copy, Debug)]
pub struct Program<'a> {
    /// The bytes of its file.
    pub file: &'a [u8],
    /// The absolute path of its file, which the program finds under `/proc/self/exe`.
    pub path: &'a [u8],
    /// Its arguments; the first is its name.
    pub arguments: &'a [&'a [u8]],
    /// Its environment, each a `NAME=value`.
    pub environment: &'a [&'a [u8]],
}

/// Where a program starts. All other registers are 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Start {
    /// The address of the first instruction.
    pub pc: u64,
    /// The stack pointer.
    pub sp: u64,
}

/// Why a program can't be started. What was mapped until then stays mapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The file is no program this crate can load.
    Elf(ElfError),
    /// The arena can't take this many bytes, at the alignment they need.
    Room(u64),
    /// The host refused to map a part of the program, or its stack, at this address.
    Refused(u64),
    /// What was just mapped at this address can't be written.
    Fault(u64),
    /// The arguments and the environment take more than a quarter of the stack.
    TooLong,
    /// An argument, a variable or the path holds a zero byte, which would end it early.
    ZeroByte,
    /// The host has no random bytes to give.
    Random(Errno),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Elf(e) => e.fmt(f),
            LoadError::Room(size) => write!(f, "no room for {size:#x} bytes in the guest's arena"),
            LoadError::Refused(at) => write!(f, "the host refused to map guest memory at {at:#x}"),
            LoadError::Fault(at) => write!(f, "guest memory at {at:#x} can't be written"),
            LoadError::TooLong => write!(f, "the arguments and the environment are too long"),
            LoadError::ZeroByte => write!(f, "an argument, a variable or the path has a zero byte"),
            LoadError::Random(e) => write!(f, "no random bytes for the program: error {}", e.0),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<ElfError> for LoadError {
    fn from(e: ElfError) -> LoadError {
        LoadError::Elf(e)
    }
}

/// A running program, but for its registers and the bytes of its memory.
#[derive(Debug)]
pub struct Process {
    pub(crate) page: PageSize,
    pub(crate) path: Vec<u8>,
    /// The thread's, with zeros behind it.
    pub(crate) name: [u8; NAME],
    pub(crate) space: Space,
    /// Where the heap that `brk` moves begins and ends. It begins with a page.
    pub(crate) heap: Range<u64>,
    /// The end of the addresses for `mmap`, which gives out the highest free ones first.
    pub(crate) mappings_end: u64,
    pub(crate) signals: Signals,
    /// When SIGALRM is due, by the monotonic clock.
    pub(crate) alarm: Option<Duration>,
    /// The descriptors that would close if the program started another, which it can't: it can ask.
    pub(crate) closing: BTreeSet<i32>,
    /// What is left to tell of each directory that is being read, by its descriptor.
    pub(crate) listings: BTreeMap<i32, VecDeque<Entry>>,
    /// What the last calls that moved bytes left. It stays, as new memory for each such call costs more than the copy.
    pub(crate) bytes: Vec<u8>,
}

/// How long the name of a thread is, with the zero behind it.
pub(crate) const NAME: usize = 16;

/// What the kernel calls a program that it starts: its file's name, as much as fits.
fn name(path: &[u8]) -> [u8; NAME] {
    let file = path.rsplit(|&byte| byte == b'/').next().unwrap_or(path);
    let mut name = [0; NAME];
    for (to, from) in name[..NAME - 1].iter_mut().zip(file) {
        *to = *from;
    }
    name
}

impl Process {
    /// Loads a program and makes its stack.
    ///
    /// # Errors
    /// The file is no static arm64 program, or there is no room for it.
    pub fn load(
        machine: &Machine,
        program: &Program<'_>,
        memory: &mut impl Memory,
        os: &mut impl Os,
    ) -> Result<(Process, Start), LoadError> {
        let page = machine.page;
        let mut image = Image::parse(program.file, page)?;
        let start = page
            .ceil(machine.arena.start)
            .ok_or(LoadError::Room(STACK_SIZE))?;
        let end = page.floor(machine.arena.end);

        // From the bottom up: the program, if it can move, and its heap. From the top down: the stack,
        // a page never mapped, which catches a stack that grew too far, and what `mmap` gives.
        if let Some(align) = image.movable {
            let size = image.end();
            let base = start
                .checked_next_multiple_of(align)
                .filter(|base| base.checked_add(size).is_some_and(|top| top <= end))
                .ok_or(LoadError::Room(size))?;
            image = image.moved(base);
        }
        // A program of fixed addresses may lie in the arena too.
        let heap = page
            .ceil(image.end())
            .filter(|top| (start..end).contains(top))
            .unwrap_or(start);
        let stack = end
            .checked_sub(STACK_SIZE)
            .filter(|&stack| stack >= heap.saturating_add(page.bytes()))
            .ok_or(LoadError::Room(STACK_SIZE))?;

        let mut process = Process {
            page,
            path: program.path.to_vec(),
            name: name(program.path),
            space: Space::default(),
            heap: heap..heap,
            mappings_end: stack - page.bytes(),
            signals: Signals::new(),
            alarm: None,
            closing: BTreeSet::new(),
            listings: BTreeMap::new(),
            bytes: Vec::new(),
        };
        for segment in &image.segments {
            let first = page.floor(segment.range.start);
            let last = page
                .ceil(segment.range.end)
                .ok_or(LoadError::Refused(first))?;
            process.place(
                memory,
                first..last,
                segment.rights,
                segment.range.start,
                &program.file[segment.file.clone()],
            )?;
        }

        let mut random = [0; 16];
        os.random(&mut random).map_err(LoadError::Random)?;
        let (sp, bytes) = first_stack(machine, program, &image, &random, end)?;
        let rights = Rights::new(true, true, image.stack_executable);
        process.place(memory, stack..end, rights, sp, &bytes)?;
        Ok((
            process,
            Start {
                pc: image.entry,
                sp,
            },
        ))
    }

    /// Maps `range` and puts `bytes` at `address` in it.
    fn place(
        &mut self,
        memory: &mut impl Memory,
        range: Range<u64>,
        rights: Rights,
        address: u64,
        bytes: &[u8],
    ) -> Result<(), LoadError> {
        let refused = |Refused| LoadError::Refused(range.start);
        // A program of fixed addresses may lie where the stack goes.
        if !self.space.mapped(&range).is_empty() {
            return Err(LoadError::Refused(range.start));
        }
        memory
            .map(range.clone(), Rights::READ_WRITE)
            .map_err(refused)?;
        memory
            .write(address, bytes)
            .map_err(|Fault| LoadError::Fault(address))?;
        if rights != Rights::READ_WRITE {
            memory.protect(range.clone(), rights).map_err(refused)?;
        }
        self.space.set(range, Some(rights));
        Ok(())
    }
}

/// The start of the stack as the kernel leaves it: the address it gets, and its bytes up to `top`.
///
/// From the bottom: the number of arguments, their addresses, 0, those of the environment, 0, and the
/// auxiliary vector; then, at no promised place, the bytes all of these name.
fn first_stack(
    machine: &Machine,
    program: &Program<'_>,
    image: &Image,
    random: &[u8; 16],
    top: u64,
) -> Result<(u64, Vec<u8>), LoadError> {
    let strings = || {
        program
            .arguments
            .iter()
            .chain(program.environment)
            .chain([&program.path])
    };
    if strings().any(|s| s.contains(&0)) {
        return Err(LoadError::ZeroByte);
    }

    let mut data = random.to_vec();
    let mut offsets = Vec::new();
    for string in strings().chain([&&b"aarch64"[..]]) {
        offsets.push(data.len() as u64);
        data.extend_from_slice(string);
        data.push(0);
    }
    // The vector below it needs the same alignment, and an even number of words.
    data.resize(data.len().next_multiple_of(16), 0);
    // Checked before any address is made from it. A word for each string is counted too.
    if (data.len() + 8 * offsets.len()) as u64 > STACK_SIZE / 4 {
        return Err(LoadError::TooLong);
    }
    let data_at = top - data.len() as u64;
    for offset in &mut offsets {
        *offset += data_at;
    }
    let (arguments, rest) = offsets.split_at(program.arguments.len());
    let (environment, rest) = rest.split_at(program.environment.len());
    let [path, platform] = rest else {
        return Err(LoadError::TooLong);
    };

    let mut words = vec![arguments.len() as u64];
    words.extend_from_slice(arguments);
    words.push(0);
    words.extend_from_slice(environment);
    words.push(0);
    let auxiliary: [(u64, u64); 19] = [
        (3, image.headers.unwrap_or(0)),     // AT_PHDR
        (4, u64::from(PROGRAM_HEADER_SIZE)), // AT_PHENT
        (5, u64::from(image.header_count)),  // AT_PHNUM
        (6, machine.page.bytes()),           // AT_PAGESZ
        (7, 0),                              // AT_BASE: there is no dynamic linker
        (8, 0),                              // AT_FLAGS
        (9, image.entry),                    // AT_ENTRY
        (11, USER),                          // AT_UID
        (12, USER),                          // AT_EUID
        (13, USER),                          // AT_GID
        (14, USER),                          // AT_EGID
        (15, *platform),                     // AT_PLATFORM
        (16, machine.hwcap),                 // AT_HWCAP
        (17, 100),                           // AT_CLKTCK
        (23, 0),                             // AT_SECURE
        (25, data_at),                       // AT_RANDOM
        (26, machine.hwcap2),                // AT_HWCAP2
        (31, *path),                         // AT_EXECFN
        (0, 0),                              // AT_NULL
    ];
    words.extend(auxiliary.iter().flat_map(|&(kind, value)| [kind, value]));
    if words.len() % 2 != 0 {
        // SP is a multiple of 16, and the count of arguments is at SP: the gap goes above.
        words.push(0);
    }

    let mut bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    let sp = data_at - bytes.len() as u64;
    bytes.append(&mut data);
    Ok((sp, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{ARENA, DYN, Desk, EXEC, PAGE, Ram, byte_at, elf, machine, two_segments};

    fn load(file: &[u8], arguments: &[&[u8]]) -> Result<(Process, Start, Ram), LoadError> {
        let mut ram = Ram::default();
        let program = Program {
            file,
            path: b"/bin/program",
            arguments,
            environment: &[b"A=1", b"B=2"],
        };
        let (process, start) = Process::load(&machine(), &program, &mut ram, &mut Desk::default())?;
        Ok((process, start, ram))
    }

    fn check_segments(ram: &Ram, base: u64) {
        assert_eq!(ram.rights(base), Some(Rights::new(true, false, true)));
        assert_eq!(ram.rights(base + 0x1_1100), Some(Rights::READ_WRITE));
        assert_eq!(ram.peek::<4>(base), *b"\x7fELF");
        let data: [u8; 0x200] = ram.peek(base + 0x1_1100);
        assert_eq!(data, std::array::from_fn(|i| byte_at(0x1100 + i)));
        assert_eq!(
            ram.peek::<0x3d00>(base + 0x1_1300),
            [0; 0x3d00],
            "zeros follow the file"
        );
    }

    #[test]
    fn a_program_of_fixed_addresses_lands_on_them() {
        let (process, start, ram) =
            load(&elf(EXEC, 0x40_0200, &two_segments(0x40_0000)), &[]).unwrap();
        assert_eq!(start.pc, 0x40_0200);
        check_segments(&ram, 0x40_0000);
        assert_eq!(process.heap, ARENA.start..ARENA.start);
    }

    #[test]
    fn a_static_pie_lands_in_the_arena_with_its_heap_above() {
        let (process, start, ram) = load(&elf(DYN, 0x200, &two_segments(0)), &[]).unwrap();
        assert_eq!(start.pc, ARENA.start + 0x200);
        check_segments(&ram, ARENA.start);
        assert_eq!(process.heap.start, ARENA.start + 0x1_8000);
    }

    #[test]
    fn a_fixed_program_inside_the_arena_keeps_its_heap_above_itself() {
        let base = ARENA.start + 0x10_0000;
        let (process, ..) = load(&elf(EXEC, base, &two_segments(base)), &[]).unwrap();
        assert_eq!(process.heap.start, base + 0x1_8000);
    }

    /// The whole of the first stack, read back as a program reads it.
    #[test]
    fn the_stack_holds_arguments_environment_and_auxiliary_vector() {
        let file = elf(DYN, 0x200, &two_segments(0));
        // An odd and an even number of words come to the same alignment.
        for arguments in [&[&b"name"[..], b"", b"two words"][..], &[b"name", b"x"]] {
            let (_, start, ram) = load(&file, arguments).unwrap();
            assert_eq!(start.sp % 16, 0);
            assert!((ARENA.end - STACK_SIZE..ARENA.end).contains(&start.sp));
            assert_eq!(ram.rights(start.sp), Some(Rights::READ_WRITE));
            assert_eq!(ram.rights(ARENA.end - STACK_SIZE), Some(Rights::READ_WRITE));
            assert_eq!(ram.rights(ARENA.end - STACK_SIZE - 1), None);

            let mut at = start.sp;
            let mut next = || {
                at += 8;
                ram.word(at - 8)
            };
            assert_eq!(next(), arguments.len() as u64);
            for argument in arguments {
                assert_eq!(ram.string(next()), *argument);
            }
            assert_eq!(next(), 0);
            assert_eq!(ram.string(next()), b"A=1");
            assert_eq!(ram.string(next()), b"B=2");
            assert_eq!(next(), 0);

            let mut auxiliary = BTreeMap::new();
            loop {
                let (kind, value) = (next(), next());
                if kind == 0 {
                    break;
                }
                assert_eq!(auxiliary.insert(kind, value), None, "twice: {kind}");
            }
            let mut take = |kind| auxiliary.remove(&kind).unwrap();
            assert_eq!(take(3), ARENA.start + 64);
            assert_eq!(take(4), 56);
            assert_eq!(take(5), 2);
            assert_eq!(take(6), PAGE);
            assert_eq!(take(7), 0);
            assert_eq!(take(9), start.pc);
            assert_eq!([take(11), take(12), take(13), take(14)], [USER; 4]);
            assert_eq!(ram.string(take(15)), b"aarch64");
            assert_eq!((take(16), take(26)), (0x103, 0x8));
            assert_eq!(ram.peek::<16>(take(25)), [0xa5; 16]);
            assert_eq!(ram.string(take(31)), b"/bin/program");
            assert_eq!((take(8), take(17), take(23)), (0, 100, 0));
            assert!(auxiliary.is_empty());
        }
    }

    #[test]
    fn what_the_stack_cannot_hold_is_refused() {
        let file = elf(DYN, 0x200, &two_segments(0));
        let long = vec![b'x'; STACK_SIZE as usize / 4];
        assert_eq!(load(&file, &[&long]).unwrap_err(), LoadError::TooLong);
        assert_eq!(
            load(&file, &vec![&b""[..]; 300_000]).unwrap_err(),
            LoadError::TooLong
        );
        assert_eq!(load(&file, &[b"a\0b"]).unwrap_err(), LoadError::ZeroByte);
    }

    #[test]
    fn a_program_too_large_for_the_arena_is_refused() {
        let mut headers = two_segments(0);
        headers[1].size = ARENA.end - ARENA.start;
        let error = load(&elf(DYN, 0x200, &headers), &[]).unwrap_err();
        assert!(matches!(error, LoadError::Room(_)));
        // It fits by itself, but leaves no room for a stack.
        headers[1].size -= 0x10_0000;
        let error = load(&elf(DYN, 0x200, &headers), &[]).unwrap_err();
        assert_eq!(error, LoadError::Room(STACK_SIZE));
        headers = two_segments(0);
        headers[1].align = 1 << 63;
        let error = load(&elf(DYN, 0x200, &headers), &[]).unwrap_err();
        assert!(matches!(error, LoadError::Room(_)));
    }

    #[test]
    fn a_program_on_memory_of_the_host_or_the_stack_is_refused() {
        let error = load(&elf(EXEC, 0, &two_segments(0)), &[]).unwrap_err();
        assert_eq!(error, LoadError::Refused(0));
        let base = ARENA.end - 0x10_0000;
        let error = load(&elf(EXEC, base, &two_segments(base)), &[]).unwrap_err();
        assert_eq!(error, LoadError::Room(STACK_SIZE));
        // It begins on the last page of the stack and ends above the arena.
        let base = ARENA.end - PAGE;
        let error = load(&elf(EXEC, base, &two_segments(base)), &[]).unwrap_err();
        assert_eq!(error, LoadError::Refused(ARENA.end - STACK_SIZE));
    }
}
