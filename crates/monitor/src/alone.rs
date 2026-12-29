//! One vCPU alone in ARM code, for a pair of exclusives that something [comes between](state::Cpu::BETWEEN).
//!
//! What such a pair has read in between may be out of date though the value at its own address is not: docs/interfaces.md,
//! "Exclusives". So its store fails once, and from then on the others are kept out of ARM code and from what is stored by hand, until the
//! store of the program's next try is done. That one has seen nothing but what stands.
//!
//! **Nobody is kept out for long.** The program may never try again, or its thread may have lost its vCPU. So whoever waits ends it once
//! [`WHOLE`] is over, which has room for a few hundred such tries, and the next such store, which can't know what has happened since, fails
//! once more. Where nobody waits, it lasts for as long as nobody does.
//!
//! **Nor often for nothing.** Each time has its [price](PRICE), which who gets its store done has back. With [`AHEAD`] of it owed no such store keeps anybody out:
//! it only fails, as ARM lets it, until enough time is over. So all programs together, whatever they do, keep the others out in vain for
//! a twentieth of any 10 ms at most, and for half of that in the long run.
//!
//! **One at a time**, for all addresses. A second vCPU that asks meanwhile gets no answer but that its store has failed, and waits like the
//! others as it goes back in. So nobody who keeps others out waits for one who does.
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::lock::step;

#[cfg(target_os = "none")]
pub(crate) use here::*;

#[cfg(all(test, not(target_os = "none")))]
mod tests;

/// It is not to be ended by others: he is storing.
const FIRM: u64 = 1 << 7;
const WHO: u64 = FIRM - 1;

/// For so long, in 100 us, one vCPU keeps the others out at most.
const WHOLE: u64 = 1;
/// What that costs if nothing comes of it, in the same.
const PRICE: u64 = 40;
/// Who owes no more than this may do it: three times one after the other, and then once in each [`PRICE`].
const AHEAD: u64 = 2 * PRICE;

/// Every entry into translated code loads the first, so nothing that others write often is beside it.
#[repr(align(128))]
struct Alone {
    /// Who keeps the others out: his number and 1, [`FIRM`], and from bit 8 on when others may end that, by the counter. 0: nobody.
    ///
    /// Whoever begins stores this first and then looks who is inside, and whoever goes in says that first and then looks here.
    whose: AtomicU64,
    /// By the counter, when all is paid for.
    owed: AtomicU64,
}

/// The counter, and how much of it 100 us are.
#[derive(Clone, Copy)]
struct Time {
    now: u64,
    unit: u64,
}

fn owns(word: u64, cpu: usize) -> bool {
    word & WHO == cpu as u64 + 1
}

/// Whether whoever waits may end it now.
fn may_be_ended(word: u64, time: Time) -> bool {
    // The counter's highest bits are not there, and the difference is right without them. One that ends later than any can is from before
    // the counter was set back.
    let left = (word & !0xff).wrapping_sub(time.now << 8).cast_signed() >> 8;
    word & FIRM == 0 && !(1..=(WHOLE * time.unit).cast_signed()).contains(&left)
}

impl Alone {
    const fn new() -> Alone {
        Alone {
            whose: AtomicU64::new(0),
            owed: AtomicU64::new(0),
        }
    }

    #[inline(always)]
    fn is_anothers(&self, cpu: usize) -> bool {
        step();
        let word = self.whose.load(SeqCst);
        word != 0 && !owns(word, cpu)
    }

    /// Whom `cpu` has to wait for, by number, if anybody keeps it out.
    fn waits_for(&self, cpu: usize, time: Time) -> Option<u32> {
        step();
        let word = self.whose.load(SeqCst);
        if word == 0 || owns(word, cpu) {
            return None;
        }
        if may_be_ended(word, time) {
            self.end(word);
        }
        Some((word & WHO) as u32 - 1)
    }

    /// If another one has begun since, that goes on.
    fn end(&self, word: u64) {
        step();
        let _ = self.whose.compare_exchange(word, 0, SeqCst, SeqCst);
    }

    /// Whether it is time to pay for one more, which it does.
    fn pays(&self, Time { now, unit }: Time) -> bool {
        step();
        let pays = |owed: u64| {
            // More than anybody can owe is from before the counter was set back.
            let owes =
                Some(owed.saturating_sub(now)).filter(|&owes| owes <= (AHEAD + PRICE) * unit);
            let owes = owes.unwrap_or(0);
            (owes <= AHEAD * unit).then_some(now + owes + PRICE * unit)
        };
        (self.owed.try_update(SeqCst, SeqCst, pays)).is_ok()
    }

    fn has_back(&self, unit: u64) {
        step();
        self.owed.fetch_sub(PRICE * unit, SeqCst);
    }

    /// Keeps the others out from now on: what [`Alone::end`] takes. Those that are inside still have to come out.
    fn begin(&self, cpu: usize, time: Time) -> Option<u64> {
        step();
        if self.whose.load(SeqCst) != 0 || !self.pays(time) {
            return None;
        }
        let word = (time.now + WHOLE * time.unit) << 8 | (cpu as u64 + 1);
        step();
        let begun = self.whose.compare_exchange(0, word, SeqCst, SeqCst).is_ok();
        if !begun {
            self.has_back(time.unit);
        }
        begun.then_some(word)
    }

    fn is_kept(&self, cpu: usize) -> bool {
        step();
        let word = self.whose.load(SeqCst);
        step();
        // It is his alone, and FIRM only between two calls of his that nothing comes between.
        owns(word, cpu)
            && (self.whose)
                .compare_exchange(word, word | FIRM, SeqCst, SeqCst)
                .is_ok()
    }

    fn done(&self, unit: u64) {
        step();
        self.whose.store(0, SeqCst);
        self.has_back(unit);
    }
}

#[cfg(target_os = "none")]
mod here {
    use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{Alone, Time, WHO, WHOLE};
    use crate::{patience, start, x86};

    const _: () = assert!((abi::MAX_CPUS as u64) < WHO);

    static ALONE: Alone = Alone::new();

    /// For the log: how often one began to keep the others out since the last line, for how long in all, and when the one began that hasn't said yet that
    /// it is done, or 0.
    static TIMES: AtomicU64 = AtomicU64::new(0);
    static KEPT: AtomicU64 = AtomicU64::new(0);
    static SINCE: AtomicU64 = AtomicU64::new(0);

    /// How often a vCPU was alone for a pair since this was last asked, and for how many cycles.
    pub(crate) fn taken() -> [u64; 2] {
        [&TIMES, &KEPT].map(|sum| sum.swap(0, Relaxed))
    }

    /// The last one is over, `ended` now or by whoever waited for it.
    fn note(ended: Option<Time>) {
        let since = SINCE.swap(0, Relaxed);
        if since != 0 {
            let took = ended.map_or(WHOLE * time().unit, |time| time.now.saturating_sub(since));
            KEPT.fetch_add(took, Relaxed);
        }
    }

    fn time() -> Time {
        Time {
            now: x86::rdtsc(),
            unit: start::boot().tsc_hz / 10_000,
        }
    }

    /// Whether another vCPU than this keeps it out.
    #[inline(always)]
    pub(crate) fn is_anothers(cpu: usize) -> bool {
        ALONE.is_anothers(cpu)
    }

    /// Waits until no other vCPU keeps this one out. It is in no ARM code, and says so to whoever asks.
    #[cold]
    pub(crate) fn wait(cpu: usize) {
        while let Some(other) = ALONE.waits_for(cpu, time()) {
            patience::pause_for(|cpu| cpu == other);
        }
    }

    /// This vCPU has kept the others out since [`keep_others_out`], and nobody will end it before [`done`].
    pub(crate) fn is_kept(cpu: usize) -> bool {
        ALONE.is_kept(cpu)
    }

    /// Keeps the others out from now on, if `all_out` sees to it that they are before what it is given says that it is too late for that. Not if another
    /// vCPU does so, or too much is owed.
    pub(crate) fn keep_others_out(cpu: usize, all_out: impl FnOnce(&dyn Fn() -> bool) -> bool) {
        let time = time();
        let Some(word) = ALONE.begin(cpu, time) else {
            return;
        };
        note(None);
        TIMES.fetch_add(1, Relaxed);
        SINCE.store(time.now, Relaxed);
        // Half of it is for the try.
        if !all_out(&|| x86::rdtsc() - time.now < WHOLE * time.unit / 2) {
            ALONE.end(word);
        }
    }

    /// The store is done.
    pub(crate) fn done() {
        let time = time();
        note(Some(time));
        ALONE.done(time.unit);
    }

    /// Others may end it once its time is over, but not from the moment that the store has begun.
    #[expect(clippy::disallowed_methods, reason = "it waits for its own clock")]
    #[cfg(feature = "selftest")]
    pub(crate) fn selftest(cpu: usize) {
        use super::may_be_ended;
        use core::sync::atomic::Ordering::SeqCst;
        let may_be_ended = || may_be_ended(ALONE.whose.load(SeqCst), time());
        keep_others_out(cpu, |_| true);
        while !may_be_ended() {
            core::hint::spin_loop();
        }
        assert!(is_kept(cpu), "nobody ended it");
        assert!(!may_be_ended(), "its store has begun");
        done();
        assert!(!is_kept(cpu), "it is done");
        keep_others_out(cpu, |goes_on| {
            while goes_on() {
                core::hint::spin_loop();
            }
            false
        });
        assert!(!is_kept(cpu), "they didn't come out in time");
    }
}
