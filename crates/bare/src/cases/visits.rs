//! Programs of EL0 that call functions in many pages, one after the other, as those that use libraries do.
use crate::cpu::{DONE, Frame, SVC, enter, user};
use crate::mmu::{
    Granule, MEMORY, NOT_GLOBAL, READ_ONLY, TABLE, Tables, USER, fresh, reach, settle,
};

pub(crate) const PAGE: u64 = 1 << 14;
/// What a table of the last level is for.
pub(crate) const PART: u64 = 1 << 25;
/// A program's own code, the list of what it calls behind that, and from the next part on what it calls.
const LOW: u64 = 0x10_0000_0000;
/// The same with one call alone.
const ONE: u64 = LOW + 0x100;
/// The same with a tenth of the calls.
const TENTH: u64 = LOW + 0x200;
const LIST: u64 = LOW + PAGE;
pub(crate) const FUNCTIONS: u64 = LOW + PART;
/// All may read and run it, and it stays.
const CODE: u64 = MEMORY | USER | READ_ONLY;

const RET: u32 = 0xd65f_03c0;

/// The code of a program that calls `count` functions of the list at `x0`, and all of them again until it was `x1` times.
fn calls(count: u64) -> [u32; 9] {
    [
        0xaa00_03e3,                       // 1: mov x3, x0
        0xd280_0004 | (count as u32) << 5, // mov x4, #count
        0xf840_8462,                       // 2: ldr x2, [x3], #8
        0xd63f_0040,                       // blr x2
        0xf100_0484,                       // subs x4, x4, #1
        0x54ff_ffa1,                       // b.ne 2b
        0xf100_0421,                       // subs x1, x1, #1
        0x54ff_ff21,                       // b.ne 1b
        0xd401_ffe1,                       // svc #0xfff
    ]
}

/// A program with an ASID of its own.
#[derive(Clone, Copy)]
pub(crate) struct Program {
    tables: Tables,
    asid: u64,
}

impl Program {
    /// Another vCPU's word for one that is there: its table, and its ASID.
    pub(crate) fn root(&self) -> (u64, u64) {
        (self.tables.root, self.asid)
    }

    pub(crate) fn of((root, asid): (u64, u64)) -> Program {
        let granule = Granule::K16;
        Program {
            tables: Tables { granule, root },
            asid,
        }
    }

    /// One that calls functions in `parts` last-level tables, with `pages` pages of code each. `is_shared`: these are mapped for
    /// all programs. A function goes through all pages of its table, or, if there is one table alone, each page has a function.
    ///
    /// Two of these programs with ASIDs 1 and 2 have code at the same pages, but no function at the same address.
    pub(crate) fn new(asid: u64, parts: u64, pages: u64, is_shared: bool) -> Program {
        let tables = Tables::new(Granule::K16);
        let (code, list) = (fresh(1), fresh(1));
        let through = parts > 1;
        let count = if through { parts } else { pages };
        write(code, &calls(count));
        write(code + ONE - LOW, &calls(1));
        write(code + TENTH - LOW, &calls(count / 10));
        tables.map(LOW, 3, code, CODE | NOT_GLOBAL);
        tables.map(LIST, 3, list, CODE | NOT_GLOBAL);
        let kind = if is_shared { CODE } else { CODE | NOT_GLOBAL };
        for part in 0..parts {
            let first = tables.place(FUNCTIONS + part * PART, 3);
            for page in 0..pages {
                let function = if through { part } else { page };
                // No two at the same place of their pages, or they would share an entry of the table by which jumps are found.
                let at = PAGE / 2 * (asid & 1) + function * 16;
                assert!(function * 16 < PAGE / 2, "too many functions");
                let frame = fresh(1);
                let next = if through && page + 1 < pages {
                    0x1400_0000 | (PAGE / 4) as u32
                } else {
                    RET
                };
                write(frame + at, &[next]);
                // SAFETY: an entry of a table of ours, in the same table as the first.
                let entry = unsafe { first.add(page as usize) };
                // SAFETY: as above.
                unsafe { entry.write_volatile(frame | kind | TABLE) };
                if page == 0 || !through {
                    let va = FUNCTIONS + part * PART + page * PAGE + at;
                    // SAFETY: the list's page.
                    unsafe { reach::<u64>(list + function * 8).write_volatile(va) };
                }
            }
        }
        settle();
        maintain!("ic ialluis");
        Program { tables, asid }
    }

    /// Has this vCPU run the program from now on. It forgets nothing.
    pub(crate) fn switch_to(&self) {
        set!("ttbr0_el1", self.tables.root | self.asid << 48);
    }

    /// Has the program call all its functions, `rounds` times.
    pub(crate) fn run(&self, rounds: u64) {
        self.start(LOW, rounds);
    }

    /// Has it call the first of them, once.
    pub(crate) fn run_first(&self) {
        self.start(ONE, 1);
    }

    /// Has it call the first tenth of them, once.
    pub(crate) fn run_tenth(&self) {
        self.start(TENTH, 1);
    }

    fn start(&self, at: u64, rounds: u64) {
        let mut frame: Frame = user(at, LIST, rounds);
        enter(&mut frame);
        assert!(
            frame.class() == SVC && frame.esr & 0xffff == DONE,
            "the program ended by {:x} at {:x}",
            frame.esr,
            frame.elr
        );
    }

    /// A page of functions, as a TLBI of this ASID names it.
    pub(crate) fn named(&self, page: u64) -> u64 {
        self.asid << 48 | (FUNCTIONS + page * PAGE) >> 12
    }
}

fn write(at: u64, words: &[u32]) {
    for (at, word) in (at..).step_by(4).zip(words) {
        // SAFETY: a page of ours.
        unsafe { reach::<u32>(at).write_volatile(*word) };
        maintain!("dc cvau", reach::<u8>(at) as u64);
    }
}
