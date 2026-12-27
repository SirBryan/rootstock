//! Who may take how much of the memory. All shares and their reasons are here.
//!
//! [`divide`] gives nine sixteenths of all to the heap and seven to translated code, so that both run full at once. A page of a
//! program's code takes about as much for its code as for what is kept about it: macOS 26 had 61,000 pages after its login
//! and a few apps, with 12.3 KB of code and 12.6 KB of notes for each. Of the memory for code the kernel's has an eighth, three times what
//! its code took after ten minutes of use. If that runs full all the same, the kernel's pages go that nobody has used for longest, and
//! come back from the translation file: a program's go only for programs. Up to 64 MiB, half of all is for code, and a
//! quarter of that the kernel's. In EL0's part 32 MiB are for
//! lookup tables and in the kernel's 16, or a quarter if that is less. Each context has one of 1 MiB, and one of EL0's another behind it,
//! of up to 4 MiB. macOS uses four contexts at EL0 and 16 at EL1.
//!
//! The x86 page tables come first, once: half of the heap, or 32 MiB for each vCPU if that is less
//! ([`tables::make`](crate::tables::make)). They reuse their own frames and ask for no more. [`Shares`] divides the rest:
//!
//! | who | how much | what it gives up first |
//! |---|---|---|
//! | work | an eighth, at least 2.5 MiB, at most 32 MiB | nothing: it is free but while a unit is made. What stays for long takes none of it |
//! | lost | an eighth | nothing: what the allocator can't use |
//! | the translation file and the units at hand | a quarter, at most 256 MiB | the units asked for longest ago |
//! | what the code cache keeps about units | what is left | the page that has slept for longest |
//!
//! `work` is for the requests that can't be refused. The largest unit needs [`UNIT`] at once,
//! and a batch for the file has a head of less than 64 KiB. All vCPUs may make one at the same time: from a heap of
//! 512 MiB on there is room for the largest on each of 12. If less than `work` is free, others lost more than their
//! share is, and whoever is about to make a unit first has the units at hand given back, and then up to an eighth of the notes.
//!
//! They rest on the first start of macOS 26 with 2 GiB. Its notes filled 1 GB, 1.5 KB for each of 680,000 units, and 130,000
//! had to go for others while 40 % of the heap were free. Of the units it wanted, 420,000 were at hand and 390,000 had to be
//! made, with 250 MiB for the units at hand and the file.

/// Bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shares {
    /// Kept free for what is allocated for a moment, which can't be done without.
    pub(crate) work: u64,
    /// For the translation file, and units at hand.
    pub(crate) kept: u64,
    /// For what the code cache keeps about units.
    pub(crate) notes: u64,
}

/// Where the memory for translated code is to begin, if the VMM gave the heap in `heap` and right behind it that for code up to `end`: where
/// one ends and the other begins is for the monitor to say.
pub(crate) fn divide(heap: u64, end: u64) -> u64 {
    let all = end - heap;
    let code = (all / 16 * 7).max((all / 2).min(64 * MIB));
    // It is mapped with large pages.
    (end - code).next_multiple_of(2 * MIB)
}

/// How much of the memory for translated code is the kernel's.
pub(crate) fn kernel(code: u64) -> u64 {
    (code / 8).max((code / 4).min(16 * MIB))
}

/// How much of one level's part of that is for its lookup tables.
pub(crate) fn lookups(part: u64) -> u64 {
    (part / 4).min(16 * MIB)
}

/// How much EL0's part has for them, which has two for each context.
pub(crate) fn lookups_of_programs(part: u64) -> u64 {
    (part / 4).min(32 * MIB)
}

/// How many entries the second table of a context has, if there are so many bytes for tables: up to 2^18, with room for
/// six contexts.
pub(crate) fn second_entries(tables: u64) -> u32 {
    ((tables / 8).max(16) as usize / size_of::<cache::Entry>()).next_power_of_two() as u32
}

const MIB: u64 = 1 << 20;
/// `xlate::MOST_BYTES`, or more.
const UNIT: u64 = 5 << 19;

impl Shares {
    /// Of what the page tables have left.
    pub(crate) fn of(rest: u64) -> Shares {
        let part = rest / 8;
        let (work, lost) = (part.clamp(UNIT, 32 * MIB), part);
        let kept = (2 * part).min(256 * MIB);
        Shares {
            work,
            kept,
            notes: rest.saturating_sub(work + lost + kept),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_and_programs_code_have_as_much_room_as_a_page_needs_of_each() {
        let start = divide(7 * MIB, 4096 * MIB);
        assert_eq!(start, 2308 * MIB);
        let code = 4096 * MIB - start;
        let part = code - kernel(code);
        let tables = [lookups(kernel(code)), lookups_of_programs(part)];
        assert_eq!(tables, [16, 32].map(|mib| mib * MIB));
        assert_eq!(second_entries(tables[1]), 1 << 18);
        // With the page tables of eight vCPUs.
        let notes = Shares::of(start - (7 + 8 * 32) * MIB).notes;
        let by_code = (part - tables[1]) / 12_300;
        let by_notes = notes / 12_600;
        assert!(
            by_code.abs_diff(by_notes) < by_code / 16,
            "{by_code} and {by_notes} pages"
        );
    }

    #[test]
    fn a_machine_with_little_memory_has_enough_for_its_lookup_tables() {
        // What the tests' machines have: 64 MiB of each.
        let start = divide(8 * MIB, 136 * MIB);
        let code = 136 * MIB - start;
        let kernel = kernel(code);
        let parts = [code - kernel, kernel];
        assert_eq!([start, code], [72 * MIB, 64 * MIB]);
        let [user, kernel] = parts;
        let tables = [lookups_of_programs(user), lookups(kernel)];
        assert_eq!(tables, [12 * MIB, 4 * MIB]);
        let each = MIB + u64::from(second_entries(tables[0])) * 16;
        assert_eq!(tables[0] / each, 4, "macOS has so many contexts");
    }

    #[test]
    fn the_shares_are_less_than_there_is_by_what_the_allocator_may_lose() {
        for rest in [12, 24, 46, 382, 1406, 1998, 9000].map(|mib| mib * MIB) {
            let Shares { work, kept, notes } = Shares::of(rest);
            assert_eq!(work + kept + notes + rest / 8, rest);
            assert!(notes >= rest * 2 / 5, "{rest}");
            assert!(work >= xlate::MOST_BYTES as u64, "{rest}");
        }
    }
}
