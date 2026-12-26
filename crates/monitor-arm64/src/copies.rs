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

use a64::{Inst, decode};
use inplace::{Fate, Guest, is_check, silent, vet};

use crate::lock::Lock;
use crate::memory::{PAGE, word};
use crate::start::HERE;
use crate::{regions, tables, way};

/// What stands for a word that the monitor does: undefined on every CPU.
pub(crate) const TRAP: u32 = 0;
const NOP: u32 = 0xd503_201f;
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

static ALL: Lock<BTreeMap<Key, Box<Words>>> = Lock::new(BTreeMap::new());

/// What the words depend on besides the page.
fn whose(el0: bool, guest: Guest) -> u8 {
    let (code, data) = (guest.code_tags, guest.data_tags);
    [el0, code.low, code.high, data.low, data.high]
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

/// The page has a word that needs a stub, and there are none to be had with [`Stubs::Unasked`].
pub(crate) struct Needed;

/// The physical address of the copy of the page at `frame`, which is to run at `va`. The page is the system's
/// memory. This vCPU has its tables locked, and the region is in use.
pub(crate) fn get(
    frame: u64,
    va: u64,
    el0: bool,
    guest: Guest,
    stubs: Stubs,
) -> Result<u64, Needed> {
    let whose = whose(el0, guest);
    // A page without stubs is the same with any region.
    let places = match stubs {
        Stubs::Unasked => [0, 0],
        Stubs::At(at) => [0, at],
        Stubs::Nowhere => [0, 1],
    };
    let mut all = ALL.lock();
    for at in places {
        if let Some(copy) = all.get(&(frame, va, whose, at)) {
            return Ok(copy.physical());
        }
    }
    let page = Box::new(Words(core::array::from_fn(|n| {
        word(frame + 4 * n as u64).unwrap_or(TRAP)
    })));
    let mut words = Box::new(Words([TRAP; PAGE as usize / 4]));
    let mut has_stubs = false;
    for (n, (&this, to)) in page.0.iter().zip(&mut words.0).enumerate() {
        *to = match replaced(this, el0, guest) {
            _ if is_check(&page.0, n) => NOP,
            Fate::Same => this,
            Fate::Word(new) => new,
            Fate::Trap => TRAP,
            Fate::Stub(_) => {
                has_stubs = true;
                match stubs {
                    Stubs::Unasked => return Err(Needed),
                    Stubs::Nowhere => TRAP,
                    Stubs::At(at) => {
                        regions::add(at, va + 4 * n as u64, this, &guest).unwrap_or(TRAP)
                    }
                }
            }
        };
    }
    // SAFETY: the copy's own memory.
    unsafe { way::fetch_again(words.0.as_ptr().cast(), PAGE as usize) };
    let at = words.physical();
    all.insert((frame, va, whose, places[usize::from(has_stubs)]), words);
    Ok(at)
}

/// Forgets the copies of the page at `frame`.
pub(crate) fn forget(frame: u64) {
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
}

/// Forgets all copies.
pub(crate) fn forget_all() {
    let gone = core::mem::take(&mut *ALL.lock());
    tables::all(tables::Tables::clear);
    drop(gone);
}

fn replaced(word: u32, el0: bool, guest: Guest) -> Fate {
    // Its rights are EL0's, which the tables of the guest's EL1 don't know.
    let as_user = !el0 && decode(word).access().is_some_and(|access| access.user);
    if as_user || silent(word) && matches!(decode(word), Inst::Sys { .. }) {
        return Fate::Trap;
    }
    vet(word, &guest)
}
