//! Loops that are done as a whole in one stub.
//!
//! A stub borrows its registers and gives them back, which takes twice as long as what is done between. In a loop of
//! a few words it does so in every round. So a loop with such a word is moved into a stub of its own: the registers
//! are borrowed before its first round and given back wherever it is left. Only its first word is replaced in the
//! guest's page. Whoever comes into its middle, as after an interrupt, goes on there up to that word.
//!
//! The way out of the middle is known at every word, as in any stub. A loop may run on for long, so whoever
//! takes away or changes the guest's code there has to bring every vCPU out of it.

use core::ops::Range;

use a64::{Inst, Mask, decode};

use crate::asm;
use crate::fate::{Fate, Guest, is_check, vet_among};
use crate::stub::{At, Builder, Stub, has_free};
use crate::through::through;

/// As many words as the stub of a loop may have.
pub const LOOP_WORDS: usize = 128;
/// As many as the guest's loop may have.
const MOST: usize = 32;

/// A loop among the words of a page.
#[derive(Clone, Debug)]
pub struct Loop {
    /// The numbers of its words. A branch to the stub takes the place of the first one.
    pub words: Range<usize>,
    pub stub: Stub<LOOP_WORDS>,
}

/// The largest loop around the word number `at` of a page that can be done whole, and where that is worth it: `at` has a
/// stub that borrows registers, or is a load that goes through the other view or a kernel's access with a program's rights,
/// whose way to its stub and back takes longer than the rest of it.
///
/// Its last word is a branch back to its first one. Inside it may branch as it likes, and leave by any branch. It has no
/// call, nothing that depends on where it is, and nothing that traps. The words that `through` is true of are loads that
/// go [through the other view](crate::OTHER).
#[must_use]
pub fn loop_around(
    words: &[u32],
    at: usize,
    guest: &Guest,
    through: impl Fn(usize) -> bool,
) -> Option<Loop> {
    let mut found = [const { 0..0 }; MOST];
    let mut count = 0;
    for (last, &word) in words.iter().enumerate().skip(at).take(MOST) {
        if let Some(by) = back(word)
            && let Some(first) = last.checked_sub(by)
            && first <= at
            && last - first < MOST
        {
            found[count] = first..last + 1;
            count += 1;
        }
    }
    let found = &mut found[..count];
    found.sort_unstable_by_key(|words| core::cmp::Reverse(words.len()));
    found.iter().find_map(|range| {
        let stub = whole(words, range.clone(), guest, &through)?;
        Some(Loop {
            words: range.clone(),
            stub,
        })
    })
}

/// Whether `word` is LDTR, STTR or one of their like.
#[must_use]
pub fn is_as_program(word: u32) -> bool {
    decode(word).access().is_some_and(|access| access.user)
}

/// Where an instruction goes.
enum Flow {
    On,
    /// To the word so many behind it, or on.
    To(isize),
    /// Elsewhere, or it depends on its address.
    Bound,
}

fn flow(word: u32) -> Flow {
    match decode(word) {
        Inst::B { off } => Flow::To(off as isize / 4),
        Inst::BCond { off, .. } | Inst::Cbz { off, .. } | Inst::Tbz { off, .. } => {
            Flow::To(off as isize / 4)
        }
        Inst::Bl { .. }
        | Inst::BranchReg { .. }
        | Inst::Exc { .. }
        | Inst::Eret { .. }
        | Inst::Adr { .. }
        | Inst::Adrp { .. }
        | Inst::LoadLit { .. }
        | Inst::VLoadLit { .. }
        | Inst::PrefetchLit { .. } => Flow::Bound,
        _ => Flow::On,
    }
}

/// How many words a branch goes back, if it does. The same as [`flow`] says, but quick: a page has many words that
/// borrow, and each is asked about all behind it.
pub(crate) fn back(word: u32) -> Option<usize> {
    let (bits, from) = match word >> 24 {
        // B
        0x14..=0x17 => (26, 0),
        // B.cond, CBZ, CBNZ
        0x54 | 0x34 | 0x35 | 0xb4 | 0xb5 => (19, 5),
        // TBZ, TBNZ
        0x36 | 0x37 | 0xb6 | 0xb7 => (14, 5),
        _ => return None,
    };
    let by = ((word >> from) << (32 - bits)) as i32 >> (32 - bits);
    (by <= 0).then_some(by.unsigned_abs() as usize)
}

/// The stub for the loop at `range` of the page.
fn whole(
    page: &[u32],
    range: Range<usize>,
    guest: &Guest,
    goes_through: impl Fn(usize) -> bool,
) -> Option<Stub<LOOP_WORDS>> {
    let words = page.get(range.clone())?;
    if words.iter().any(|&word| matches!(flow(word), Flow::Bound)) {
        return None;
    }
    let mut taken = Mask::default();
    for &word in words {
        let inst = decode(word);
        taken = taken | inst.uses() | inst.defs();
    }
    let fate = |n: usize, word: u32| {
        if is_check(page, range.start + n) {
            Fate::Word(asm::NOP)
        } else if goes_through(range.start + n) {
            // It has no literal, for which the address would count.
            through(word, guest, 0, Some(taken)).map_or(Fate::Trap, Fate::Stub)
        } else {
            vet_among(word, guest, taken)
        }
    };
    let (mut generals, mut vectors) = (0, 0);
    for (n, &word) in words.iter().enumerate() {
        match (flow(word), fate(n, word)) {
            (Flow::Bound, _) | (_, Fate::Trap) => return None,
            (_, Fate::Stub(stub)) => {
                let one = stub.borrowed();
                (generals, vectors) = (one.0.max(generals), one.1.max(vectors));
            }
            _ => {}
        }
    }
    // A kernel's accesses as a program borrow nothing, and yet the way there and back is most of them.
    let has_way = range.clone().any(&goes_through)
        || guest.kernel.is_some() && words.iter().any(|&word| is_as_program(word));
    if generals == 0 && !has_way || !has_free(taken, generals, vectors) {
        return None;
    }

    let mut b = Builder::<LOOP_WORDS>::new(taken, generals, vectors);
    // Where each of its instructions begins in the stub, and each branch: its place there, the word, and
    // what it goes to.
    let mut begins = [0; MOST];
    let mut branches = [(0, 0, 0); MOST];
    let mut count = 0;
    for (n, &word) in words.iter().enumerate() {
        let of = n as i16;
        b.begin(of);
        begins[n] = b.here();
        if let Flow::To(by) = flow(word) {
            branches[count] = (b.here(), word, n as isize + by);
            count += 1;
        }
        match fate(n, word) {
            Fate::Same => b.push(At::Before, word),
            Fate::Word(new) => b.push(At::Before, new),
            Fate::Stub(stub) if b.take_in(&stub, of) => {}
            Fate::Stub(_) | Fate::Trap => return None,
        }
    }
    // The ways out, each once: first the one behind the last word.
    let mut out = [(0, 0); MOST + 1];
    let mut ways = 1;
    out[0] = (words.len() as isize, b.here());
    b.go(words.len() as i16);
    for &(at, word, to) in &branches[..count] {
        let inside = usize::try_from(to).ok().filter(|&to| to < words.len());
        let known = out[..ways].iter().find(|(target, _)| *target == to);
        let place = match (inside, known) {
            (Some(to), _) => begins[to],
            (None, Some(&(_, place))) => place,
            (None, None) => {
                let place = b.here();
                out[ways] = (to, place);
                ways += 1;
                b.go(i16::try_from(to).ok()?);
                place
            }
        };
        b.replace(at as usize, asm::branch_to(word, place - at));
    }
    b.into_loop()
}
