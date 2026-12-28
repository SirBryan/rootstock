//! The code of the case `relay`, in the instructions of ARM and of x86-64: the same programs, from the same random numbers, so
//! that a machine that translates can be compared with one that doesn't.
//!
//! A program has functions of its own and calls others of a library that all share. The longer it runs the more of them it
//! has been to, and it goes back to those it knows. Each function reads a number eight times in some fifty instructions,
//! branches as often, and writes one or two.

/// The programs that hand on to each other, and those of a second relay, which are more than a machine may keep tables for.
pub const PROGRAMS: usize = 50;
pub const MANY: usize = 100;
/// The calls that a program makes before it hands on.
pub const RUNS: [usize; 6] = [320, 1_280, 2_560, 7_680, 25_600, 128_000];

const PAGE: u64 = 1 << 14;
/// Where a program has its functions, and what calls them behind.
pub const OWN: u64 = 0x10_0000_0000;
pub const OWN_PAGES: u64 = 4;
pub const DRIVER: u64 = OWN + 3 * PAGE;
/// The library.
pub const LIBRARY: u64 = OWN + (2 << 25);
pub const LIBRARY_PAGES: u64 = 128;
/// The program's numbers.
pub const DATA: u64 = OWN + (3 << 25);
pub const DATA_PAGES: u64 = 4;
/// The kernel's functions, what calls them, and its numbers, wherever that is.
pub const KERNEL_PAGES: u64 = 18;
/// Ways through the kernel.
pub const WAYS: u64 = 8;
const KERNEL_FUNCTIONS: u64 = 512;
const KERNEL_CALLS: usize = 128;

/// From one function to the next. What is between them never runs, as in all programs.
const APART: u64 = 512;
const OWN_FUNCTIONS: u64 = 3 * PAGE / APART;
const LIBRARY_FUNCTIONS: u64 = LIBRARY_PAGES * PAGE / APART;
/// Of the library, for each program.
const CALLED: u64 = 256;
/// The calls until a program begins again with the first, and those between two looks whether it is to end.
const CALLS: usize = 2048;
const LOOK: usize = 16;

/// Which instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cpu {
    Arm,
    X86,
}

/// Numbers by chance, the same each time.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Instructions as bytes, at the address that they are for.
struct Code {
    cpu: Cpu,
    at: u64,
    bytes: [u8; APART as usize],
    len: usize,
}

impl Code {
    const fn new(cpu: Cpu, at: u64) -> Code {
        Code {
            cpu,
            at,
            bytes: [0; APART as usize],
            len: 0,
        }
    }

    fn add(&mut self, arm: u32, x86: &[u8]) {
        match self.cpu {
            Cpu::Arm => self.put(&arm.to_le_bytes()),
            Cpu::X86 => self.put(x86),
        }
    }

    fn put(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if let Some(place) = self.bytes.get_mut(self.len) {
                *place = byte;
            }
            self.len += 1;
        }
    }

    /// The same with four more bytes, for an instruction of x86-64 that ends with a number.
    fn add_long(&mut self, arm: u32, x86: &[u8], number: u32) {
        self.add(arm, x86);
        if self.cpu == Cpu::X86 {
            self.put(&number.to_le_bytes());
        }
    }

    const fn here(&self) -> u64 {
        self.at + self.len as u64
    }

    /// Calls what is at `to`.
    fn call(&mut self, to: u64) {
        let by = to.wrapping_sub(self.here());
        self.add_long(
            0x9400_0000 | (by >> 2) as u32 & 0x3ff_ffff,
            &[0xe8],
            (by as u32).wrapping_sub(5),
        );
    }
}

/// A function at `at`, whose numbers are in the page at `data`. In ARM's registers x9 to x12, in x86-64's rax, rcx, rdx and rsi, and r10 is 0.
fn function(code: &mut Code, data: u64, random: &mut Random) {
    let pages = (data >> 12).wrapping_sub(code.here() >> 12) as u32;
    let by = data.wrapping_sub(code.here()) as u32;
    // adrp x10
    let page = 0x9000_000a | (pages & 3) << 29 | (pages >> 2 & 0x7_ffff) << 5;
    code.add_long(page, &[0x48, 0x8d, 0x35], by.wrapping_sub(7)); // lea rsi, [rip + ..]
    for block in 0..7 {
        let r = random.next();
        let (number, other) = (r as u32 & 0x7ff, (r >> 40) as u32 & 0x7ff);
        let (bit, over) = ((r >> 11) as u32 & 31, (r >> 16) as usize % 3 + 1);
        code.add(0x8b0b_0129, &[0x48, 0x01, 0xc8]); // add x9, x9, x11
        code.add_long(0xf940_014b | number << 10, &[0x48, 0x8b, 0x8e], number * 8); // ldr x11, [x10, ..]
        code.add(0xca09_016c, &[0x48, 0x89, 0xca, 0x48, 0x31, 0xc2]); // eor x12, x11, x9
        let mut rest = Code::new(code.cpu, 0);
        let mut ends = [0; 5];
        for n in 0..4 {
            match n {
                0 => rest.add(0x9100_0529, &[0x48, 0x83, 0xc0, 0x01]), // add x9, x9, #1
                1 => rest.add(0xaa0c_0129, &[0x48, 0x09, 0xd0]),       // orr x9, x9, x12
                2 => rest.add(0xd343_fd29, &[0x48, 0xc1, 0xe8, 0x03]), // lsr x9, x9, #3
                _ if block % 4 == 1 => {
                    // str x12, [x10, ..]
                    let words = 0xf900_014c | other << 10;
                    rest.add_long(words, &[0x48, 0x89, 0x96], other * 8);
                }
                _ => rest.add(0xcb0b_018c, &[0x48, 0x29, 0xca]), // sub x12, x12, x11
            }
            ends[n + 1] = rest.len;
        }
        // Over up to three of these: by a bit of the number, always, or never.
        let (short, to) = (ends[over] as u8, (over as u32 + 1) << 5);
        match r >> 20 & 15 {
            0 => code.add(
                0x3600_000b | bit << 19 | to,
                &[0x0f, 0xba, 0xe1, bit as u8, 0x73, short],
            ),
            1..6 => code.add(0xb400_001f | to, &[0x4d, 0x85, 0xd2, 0x74, short]),
            _ => code.add(0xb500_001f | to, &[0x4d, 0x85, 0xd2, 0x75, short]),
        }
        let its = rest.bytes;
        code.put(&its[..rest.len]);
    }
    code.add(0xd65f_03c0, &[0xc3]);
}

/// Functions `from..from + count`, at `at` with their numbers in some of the pages at `data`: each address and its bytes to `put`.
fn functions(
    cpu: Cpu,
    at: u64,
    count: u64,
    data: (u64, u64),
    random: &mut Random,
    put: &mut dyn FnMut(u64, &[u8]),
) {
    for n in 0..count {
        let mut code = Code::new(cpu, at + n * APART);
        let page = random.next() % data.1;
        function(&mut code, data.0 + page * PAGE, random);
        put(code.at, &code.bytes[..code.len.min(APART as usize)]);
    }
}

/// The library's code, by its addresses.
pub fn library(cpu: Cpu, put: &mut dyn FnMut(u64, &[u8])) {
    let mut random = Random(0x1234_5678_9abc_def1);
    functions(
        cpu,
        LIBRARY,
        LIBRARY_FUNCTIONS,
        (DATA, DATA_PAGES),
        &mut random,
        put,
    );
}

/// The code of program `n`, by its addresses. It begins at [`DRIVER`] with the number of its calls in x0 or edi, and ends with `svc #0xfff` or
/// `syscall`.
pub fn program(cpu: Cpu, n: usize, put: &mut dyn FnMut(u64, &[u8])) {
    let mut random = Random((n as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    functions(
        cpu,
        OWN,
        OWN_FUNCTIONS,
        (DATA, DATA_PAGES),
        &mut random,
        put,
    );
    let mut known = [0; (OWN_FUNCTIONS + CALLED) as usize];
    for (n, at) in known.iter_mut().enumerate() {
        let n = n as u64;
        // One in four is its own, until there are no more.
        *at = if n.is_multiple_of(4) && n / 4 < OWN_FUNCTIONS {
            OWN + n / 4 * APART
        } else {
            LIBRARY + random.next() % LIBRARY_FUNCTIONS * APART
        };
    }
    let mut at = DRIVER;
    let mut emit = |code: &Code| {
        put(at, &code.bytes[..code.len]);
        at += code.len as u64;
        at
    };
    let mut code = Code::new(cpu, DRIVER);
    code.add(0xaa00_03f3, &[0x31, 0xc0, 0x31, 0xc9]); // mov x19, x0
    code.add(0xd280_0009, &[0x31, 0xd2, 0x45, 0x31, 0xd2]); // mov x9, #0
    let top = emit(&code);
    let (mut next, mut seen) = (top, 0);
    for calls in 0..CALLS / LOOK {
        let mut code = Code::new(cpu, next);
        for n in 0..LOOK {
            let i = (calls * LOOK + n) as u64;
            // New ones come ever more seldom: 74 with 100 calls, 205 with 500, all with 2,000.
            let is_new = seen == 0 || random.next() % (i + 130) < 130;
            let which = if is_new && seen < known.len() {
                seen += 1;
                seen - 1
            } else {
                // Rather one of the last.
                let back = (random.next() % seen as u64).min(random.next() % seen as u64);
                seen - 1 - back as usize
            };
            code.call(known[which]);
        }
        code.add(0xf100_4273, &[0x83, 0xef, 0x10]); // subs x19, x19, #16
        // Over the end of the program, where there is more to do.
        code.add(0x5400_006c, &[0x7f, 2]); // b.gt
        code.add(0xaa09_03e0, &[]); // mov x0, x9
        code.add(0xd401_ffe1, &[0x0f, 0x05]);
        next = emit(&code);
    }
    let mut code = Code::new(cpu, next);
    let by = top.wrapping_sub(next);
    code.add_long(
        0x1400_0000 | (by >> 2) as u32 & 0x3ff_ffff,
        &[0xe9],
        (by as u32).wrapping_sub(5),
    );
    emit(&code);
}

/// The kernel's code and numbers at `at`, [`KERNEL_PAGES`] pages.
pub fn kernel(cpu: Cpu, at: u64, put: &mut dyn FnMut(u64, &[u8])) {
    let mut random = Random(0xfeed_f00d_0bad_cafe);
    let data = at + (KERNEL_PAGES - 1) * PAGE;
    functions(cpu, at, KERNEL_FUNCTIONS, (data, 1), &mut random, put);
    let mut common = [0; KERNEL_CALLS];
    common.fill_with(|| at + random.next() % KERNEL_FUNCTIONS * APART);
    for way in 0..WAYS {
        let mut next = kernel_way(at, way as usize);
        let mut emit = |code: &Code| {
            put(next, &code.bytes[..code.len]);
            next += code.len as u64;
            next
        };
        let mut code = Code::new(cpu, kernel_way(at, way as usize));
        code.add(0xaa1e_03ed, &[0x45, 0x31, 0xd2]); // mov x13, x30
        let mut from = emit(&code);
        for calls in common.chunks(LOOK) {
            let mut code = Code::new(cpu, from);
            for (n, &call) in calls.iter().enumerate() {
                // A quarter is of this way alone.
                let own = at + random.next() % KERNEL_FUNCTIONS * APART;
                code.call(if n % 4 == 3 { own } else { call });
            }
            from = emit(&code);
        }
        let mut code = Code::new(cpu, from);
        code.add(0xd65f_01a0, &[0xc3]); // ret x13
        emit(&code);
    }
}

/// Where a way through the kernel begins that is at `at`. It is a function without arguments, which leaves alone what C's do.
#[must_use]
pub const fn kernel_way(at: u64, way: usize) -> u64 {
    at + (KERNEL_PAGES - 2) * PAGE + way as u64 * 2048
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// What is where doesn't overlap, and no function is longer than its place.
    #[test]
    fn all_code_has_room() {
        for cpu in [Cpu::Arm, Cpu::X86] {
            for (from, pages, what) in [
                (OWN, OWN_PAGES, 0),
                (LIBRARY, LIBRARY_PAGES, 1),
                (1 << 30, KERNEL_PAGES - 1, 2),
            ] {
                let mut parts = Vec::new();
                let mut put = |at: u64, bytes: &[u8]| parts.push((at, bytes.len() as u64));
                match what {
                    0 => program(cpu, 7, &mut put),
                    1 => library(cpu, &mut put),
                    _ => kernel(cpu, 1 << 30, &mut put),
                }
                parts.sort_unstable();
                assert!(parts[0].0 >= from, "{cpu:?}");
                for pair in parts.windows(2) {
                    assert!(pair[0].0 + pair[0].1 <= pair[1].0, "{cpu:?} {pair:x?}");
                }
                let last = parts[parts.len() - 1];
                assert!(last.0 + last.1 <= from + pages * PAGE, "{cpu:?}");
                assert!(parts.iter().all(|part| part.1 < APART), "{cpu:?}");
            }
        }
    }
}
