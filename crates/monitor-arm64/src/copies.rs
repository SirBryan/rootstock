//! The pages of code that guest code runs from: each a copy of 4 KiB of the system's memory, with the words
//! that this CPU can't do, or would do otherwise, replaced as [`inplace`] says.
//!
//! A copy is of a frame, at an address, for one level. It holds until the system says that the code has
//! changed (`IC`), as an ARM CPU's instruction cache would. All vCPUs share them: one that maps a copy has
//! its own tables locked from when it asks for the copy, and so whoever takes a copy away can take it out of
//! every vCPU's tables before its memory is another's.
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering::*};

use a64::decode;
use inplace::{Fate, Guest, loop_around, vet_page};

use crate::lock::Lock;
use crate::memory::{self, PAGE};
use crate::regions::Made;
use crate::start::HERE;
use crate::{regions, tables, way};

/// What stands for a word that the monitor does: undefined on every CPU.
pub(crate) const TRAP: u32 = 0;
/// More copies than this, and all go: 128 MiB of them.
const MOST: usize = 32768;

/// A page of the monitor's own.
#[repr(C, align(4096))]
pub(crate) struct Words(pub(crate) [u32; PAGE as usize / 4]);

impl Words {
    pub(crate) fn physical(&self) -> u64 {
        self.0.as_ptr().addr() as u64 - HERE
    }
}

/// The frame, the address, for whom ([`whose`]), and the region that its stubs are in: 0 if it has none, and 1 if it
/// does without.
type Key = (u64, u64, u8, u64);

struct Copy {
    words: Box<Words>,
    /// One of its words leads to a loop that is done whole in its stub.
    has_loop: bool,
}

static ALL: Lock<BTreeMap<Key, Copy>> = Lock::new(BTreeMap::new());

/// Whether any copy has ever had one.
static HAS_LOOPS: AtomicBool = AtomicBool::new(false);

/// Whether the CPU's FPCR has been the guest's on every vCPU so far, so that the guest reads it there.
static SAME_FPCR: AtomicBool = AtomicBool::new(true);

/// This vCPU's FPCR gets bits that the CPU has no room for: from now on every read of an FPCR traps.
pub(crate) fn distrust_fpcr() {
    if SAME_FPCR.swap(false, AcqRel) {
        // A copy that is being made was asked for before, and goes as well.
        forget_all();
    }
}

/// What the words depend on besides the page.
fn whose(guest: &Guest) -> u8 {
    let (code, data) = (guest.code_tags, guest.data_tags);
    [
        guest.kernel.is_none(),
        code.low,
        code.high,
        data.low,
        data.high,
    ]
    .into_iter()
    .fold(0, |bits, bit| bits << 1 | u8::from(bit))
}

/// Makes room for more copies, if there is none. No vCPU's tables are locked by this one.
pub(crate) fn make_room() {
    if ALL.lock().len() >= MOST {
        forget_all();
    }
}

/// Where words that need a stub get one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stubs {
    /// Nobody has looked for a place yet.
    Unasked,
    /// In the region at this address.
    At(u64),
    /// There is no place, so such words trap.
    Nowhere,
}

/// What a page needs before there can be a copy of it.
pub(crate) enum Needed {
    /// It has a word that needs a stub, and there are none to be had with [`Stubs::Unasked`].
    Stubs,
    /// The kernel uses the low half as its programs may: [`tables::keep_kernel_out`].
    ProgramsAlone,
}

/// The physical address of the copy of the page at `frame`, which is to run at `va`. The page is the system's
/// memory. This vCPU has its tables locked, and the region is in use.
pub(crate) fn get(frame: u64, va: u64, guest: &Guest, stubs: Stubs) -> Result<u64, Needed> {
    let whose = whose(guest);
    // A page without stubs is the same with any region.
    let places = match stubs {
        Stubs::Unasked => [0, 0],
        Stubs::At(at) => [0, at],
        Stubs::Nowhere => [0, 1],
    };
    let mut all = ALL.lock();
    for at in places {
        if let Some(copy) = all.get(&(frame, va, whose, at)) {
            return Ok(copy.words.physical());
        }
    }
    // Looked at under the lock, so that no copy with the old answer comes after `distrust_fpcr`.
    let guest = &Guest {
        same_fpcr: SAME_FPCR.load(Acquire),
        ..*guest
    };
    let page = memory::page(frame).unwrap_or_else(|| Box::new(Words([TRAP; PAGE as usize / 4])));
    let mut words = Box::new(Words(page.0));
    let mut has_stubs = false;
    let mut needed = None;
    let mut borrow = Vec::new();
    vet_page(&page.0, guest, |n, fate| {
        words.0[n] = match fate {
            Fate::Same => return true,
            Fate::Word(new) => new,
            Fate::Trap => TRAP,
            Fate::Stub(stub) => {
                has_stubs = true;
                let word = page.0[n];
                let as_program = || decode(word).access().is_some_and(|access| access.user);
                if guest.kernel.is_some() && !tables::is_kernel_kept_out() && as_program() {
                    needed = Some(Needed::ProgramsAlone);
                }
                match stubs {
                    Stubs::Unasked => {
                        needed = needed.take().or(Some(Needed::Stubs));
                        TRAP
                    }
                    Stubs::Nowhere => TRAP,
                    Stubs::At(at) => {
                        if stub.borrows() {
                            borrow.push(n);
                        }
                        let made = Made::One(word, *guest);
                        regions::add(at, va + 4 * n as u64, &stub, made).unwrap_or(TRAP)
                    }
                }
            }
        };
        needed.is_none()
    });
    if let Some(needed) = needed {
        return Err(needed);
    }
    let mut has_loop = false;
    if let (Stubs::At(at), true) = (stubs, has_stubs) {
        has_loop = add_loops(&page, &borrow, at, va, guest, &mut words);
        regions::written(at);
    }
    if has_loop {
        HAS_LOOPS.store(true, Release);
    }
    // SAFETY: the copy's own memory.
    unsafe { way::fetch_again(words.0.as_ptr().cast(), PAGE as usize) };
    let at = words.physical();
    let key = (frame, va, whose, places[usize::from(has_stubs)]);
    all.insert(key, Copy { words, has_loop });
    Ok(at)
}

/// Has the first word of each loop around one of the words `borrow` lead to a stub of the whole loop, in the region at
/// `at`. False: there is none.
fn add_loops(
    page: &Words,
    borrow: &[usize],
    at: u64,
    va: u64,
    guest: &Guest,
    to: &mut Words,
) -> bool {
    let mut done = 0;
    for &n in borrow {
        if n < done {
            continue;
        }
        let Some(found) = loop_around(&page.0, n, guest) else {
            continue;
        };
        let first = found.words.start;
        let made = Made::Loop(Box::new(found.stub.clone()));
        if let Some(branch) = regions::add(at, va + 4 * first as u64, &found.stub, made) {
            to.0[first] = branch;
            done = found.words.end;
        }
    }
    done != 0
}

/// Whether any code has a loop that is done whole. A vCPU can go on in one when no table has its code any more.
pub(crate) fn has_loops() -> bool {
    HAS_LOOPS.load(Acquire)
}

/// Forgets the copies of the page at `frame`. True: a vCPU may still be in a loop of its code.
pub(crate) fn forget(frame: u64) -> bool {
    let mut all = ALL.lock();
    let of_it = (frame, 0, 0, 0)..=(frame, u64::MAX, u8::MAX, u64::MAX);
    let gone: Vec<_> = all.extract_if(of_it, |_, _| true).collect();
    drop(all);
    if !gone.is_empty() {
        tables::all(|tables| {
            gone.iter()
                .for_each(|((_, va, _, _), _)| tables.drop_page(*va))
        });
    }
    gone.iter().any(|(_, copy)| copy.has_loop)
}

/// Forgets all copies. A vCPU may still be in a loop of one.
pub(crate) fn forget_all() {
    let gone = core::mem::take(&mut *ALL.lock());
    tables::clear_all();
    drop(gone);
}
