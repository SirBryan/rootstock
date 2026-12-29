//! One vCPU alone in ARM code, for a pair of exclusives that something [comes between](state::Cpu::BETWEEN).
//!
//! What such a pair has read in between may be out of date though the value at its own address is not: docs/interfaces.md,
//! "Exclusives". So its store fails once, and from then on the others are kept out of ARM code and from what is stored by hand, until the
//! store of the program's next try is done. That one has seen nothing but what stands.
//!
//! **Nobody is kept out for ever.** The program may never try again, or its thread may have lost its vCPU. So whoever waits ends it after
//! a [while](SHORTEST), and the next such store, which can't know what has happened since, fails once more. Then the while is twice as
//! long, up to [`LONGEST`]: a try that takes longer than that ends in an exception's return anyway, which opens the monitor on ARM's CPUs
//! too. Where nobody waits, it lasts for as long as nobody does.
//!
//! **One at a time**, for all addresses. A second vCPU that asks meanwhile gets no answer but that its store has failed, and waits like the
//! others as it goes back in. So nobody who keeps others out waits for one who does.

use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::{patience, start, x86};

/// Who keeps the others out: his number and 1, [`FIRM`], and from bit 8 on when that may be ended, by the counter. 0: nobody.
///
/// Whoever begins stores this first and then looks who is inside, and whoever goes in says that first and then looks here.
static ALONE: Apart = Apart(AtomicU64::new(0));

/// Every entry into translated code loads it, so nothing that others write often is beside it.
#[repr(align(128))]
struct Apart(AtomicU64);

/// It is not to be ended by others: he waits for them to come out, or is storing.
const FIRM: u64 = 1 << 7;
const WHO: u64 = FIRM - 1;
const _: () = assert!((abi::MAX_CPUS as u64) < WHO);

/// In 1 / 2^n s: 30 and 15 600 us.
const SHORTEST: u32 = 15;
const LONGEST: u32 = 6;

/// What a vCPU remembers of its last time.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Tries {
    /// It has begun and not stored since.
    is_open: bool,
    /// How often in a row others ended it.
    ended: u32,
}

fn owns(word: u64, cpu: usize) -> bool {
    word & WHO == cpu as u64 + 1
}

/// Whether another vCPU than this keeps it out.
#[inline(always)]
pub(crate) fn is_anothers(cpu: usize) -> bool {
    let word = ALONE.0.load(SeqCst);
    word != 0 && !owns(word, cpu)
}

/// Whether whoever waits may end it now.
fn may_be_ended(word: u64) -> bool {
    // The counter's highest bits are not there, and the difference is right without them.
    let since = (x86::rdtsc() << 8).wrapping_sub(word & !0xff).cast_signed();
    word & FIRM == 0 && since >= 0
}

/// Waits until no other vCPU keeps this one out. It is in no ARM code, and says so to whoever asks.
#[cold]
pub(crate) fn wait(cpu: usize) {
    loop {
        let word = ALONE.0.load(SeqCst);
        if word == 0 || owns(word, cpu) {
            return;
        }
        if may_be_ended(word) {
            let _ = ALONE.0.compare_exchange(word, 0, SeqCst, SeqCst);
            continue;
        }
        patience::pause_for(|other| other + 1 == (word & WHO) as u32);
    }
}

/// This vCPU has kept the others out since [`keep_others_out`], and nobody will end it before [`done`].
pub(crate) fn is_kept(cpu: usize) -> bool {
    let word = ALONE.0.load(SeqCst);
    // It is his alone, and FIRM only between two calls of his that nothing comes between.
    owns(word, cpu)
        && ALONE
            .0
            .compare_exchange(word, word | FIRM, SeqCst, SeqCst)
            .is_ok()
}

/// Keeps the others out from now on, once `all_out` has seen to it that they are. Not if another vCPU does so.
pub(crate) fn keep_others_out(cpu: usize, tries: &mut Tries, all_out: impl FnOnce()) {
    tries.ended = if tries.is_open { tries.ended + 1 } else { 0 };
    let own = cpu as u64 + 1;
    tries.is_open = ALONE
        .0
        .compare_exchange(0, own | FIRM, SeqCst, SeqCst)
        .is_ok();
    if tries.is_open {
        all_out();
        let while_ = start::boot().tsc_hz >> SHORTEST.saturating_sub(tries.ended).max(LONGEST);
        ALONE.0.store((x86::rdtsc() + while_) << 8 | own, SeqCst);
    }
}

/// Others may end it once its while is over, but not from the moment that the store has begun.
#[expect(clippy::disallowed_methods, reason = "it waits for its own clock")]
#[cfg(feature = "selftest")]
pub(crate) fn selftest(cpu: usize) {
    let mut tries = Tries::default();
    keep_others_out(cpu, &mut tries, || {
        assert!(!may_be_ended(ALONE.0.load(SeqCst)), "while they come out");
    });
    while !may_be_ended(ALONE.0.load(SeqCst)) {
        core::hint::spin_loop();
    }
    assert!(is_kept(cpu), "nobody ended it");
    assert!(!may_be_ended(ALONE.0.load(SeqCst)), "its store has begun");
    done(&mut tries);
    assert!(!is_kept(cpu), "it is done");
}

/// The store is done.
pub(crate) fn done(tries: &mut Tries) {
    *tries = Tries::default();
    ALONE.0.store(0, SeqCst);
}
