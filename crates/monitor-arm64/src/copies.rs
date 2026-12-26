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

use a64::decode;
use inplace::{Fate, Guest, vet_page};

use crate::lock::Lock;
use crate::memory::{self, PAGE};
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

static ALL: Lock<BTreeMap<Key, Box<Words>>> = Lock::new(BTreeMap::new());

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
            return Ok(copy.physical());
        }
    }
    let page = memory::page(frame).unwrap_or_else(|| Box::new(Words([TRAP; PAGE as usize / 4])));
    let mut words = Box::new(Words(page.0));
    let mut has_stubs = false;
    let mut needed = None;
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
                        let pc = va + 4 * n as u64;
                        regions::add(at, pc, word, guest, &stub).unwrap_or(TRAP)
                    }
                }
            }
        };
        needed.is_none()
    });
    if let Some(needed) = needed {
        return Err(needed);
    }
    if let (Stubs::At(at), true) = (stubs, has_stubs) {
        regions::written(at);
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
