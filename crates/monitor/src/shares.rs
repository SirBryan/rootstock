//! Who may take how much of the heap. All shares and their reasons are here.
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
//! share is, and whoever is about to make a unit first has the units at hand given back, and then an eighth of the notes.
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
    fn the_shares_are_less_than_there_is_by_what_the_allocator_may_lose() {
        for rest in [12, 24, 46, 382, 1406, 1998, 9000].map(|mib| mib * MIB) {
            let Shares { work, kept, notes } = Shares::of(rest);
            assert_eq!(work + kept + notes + rest / 8, rest);
            assert!(notes >= rest * 2 / 5, "{rest}");
            assert!(work >= xlate::MOST_BYTES as u64, "{rest}");
        }
    }
}
