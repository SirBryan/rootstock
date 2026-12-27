//! Whether EL0's jumps to an address in a register go from one caller to one place. Only with the feature `counts`.
//!
//! A message send ends in one branch for all calls of a program, so where it goes says nothing of a call. What says it is the
//! return address together with the target. For [`JUMPS`] in a row now and then, a vCPU's lookup tables have nothing for it, so all of
//! its jumps by them come to the runtime, and are written down here. The log gets shares, and no address.
use alloc::vec::Vec;
use core::cmp::Reverse;

/// So many jumps in a row are seen, some 20 ms after the last ones.
#[cfg(target_os = "none")]
const JUMPS: u32 = 256;
/// Callers that there is room for, and how many of the places from its first one on a caller may have.
const CALLERS: usize = 1 << 14;
const NEAR: usize = 16;
/// A caller has been seen often from here on.
const OFTEN: u32 = 8;

/// What the branch was, by the register that has its target too: message sends of macOS go by X17, calls into another library by X16.
const KINDS: [&str; 3] = ["by X17", "by X16", "by others"];

#[derive(Clone, Copy, Default)]
struct Caller {
    /// Its return address, with the kind of the branch in the two bits that are 0 in one. 0: nobody's place.
    from: u64,
    first: u64,
    last: u64,
    times: u32,
    /// So many went where the first one did, and where the one before did.
    as_first: u32,
    as_last: u32,
}

#[derive(Default)]
struct Callers {
    all: Vec<Caller>,
    /// Jumps of callers that there was no room for.
    lost: u64,
}

/// Of all jumps of one kind, how many are so.
#[derive(Debug, Default, PartialEq, Eq)]
struct Sum {
    callers: u64,
    jumps: u64,
    /// Of the callers that were seen [`OFTEN`]: they, their jumps, and the jumps of those that always went to one place.
    often: [u64; 3],
    as_first: u64,
    as_last: u64,
    /// Those of the 100, 1,000 and 4,000 callers with the most.
    most: [u64; 3],
}

impl Callers {
    const fn new() -> Callers {
        Callers {
            all: Vec::new(),
            lost: 0,
        }
    }

    fn add(&mut self, returns: u64, kind: usize, to: u64) {
        if self.all.is_empty() {
            self.all.resize(CALLERS, Caller::default());
        }
        let from = returns & !3 | kind as u64;
        let at = (from.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 50) as usize;
        let mut near = (at..at + NEAR).map(|at| at % CALLERS);
        let Some(at) = near.find(|&at| [0, from].contains(&self.all[at].from)) else {
            self.lost += 1;
            return;
        };
        let caller = &mut self.all[at];
        if caller.from == 0 {
            (caller.from, caller.first) = (from, to);
        } else {
            caller.as_first += u32::from(caller.first == to);
            caller.as_last += u32::from(caller.last == to);
        }
        caller.last = to;
        caller.times += 1;
    }

    fn sum(&self, kind: usize) -> Sum {
        let is_of = |caller: &&Caller| caller.times != 0 && caller.from & 3 == kind as u64;
        let mut all: Vec<_> = self.all.iter().filter(is_of).collect();
        all.sort_unstable_by_key(|caller| Reverse(caller.times));
        let mut sum = Sum::default();
        for (at, caller) in all.into_iter().enumerate() {
            let times = u64::from(caller.times);
            sum.callers += 1;
            sum.jumps += times;
            sum.as_first += u64::from(caller.as_first);
            sum.as_last += u64::from(caller.as_last);
            if caller.times >= OFTEN {
                let is_one = caller.as_first + 1 == caller.times;
                let of_one = if is_one { times } else { 0 };
                for (sum, more) in sum.often.iter_mut().zip([1, times, of_one]) {
                    *sum += more;
                }
            }
            for (sum, most) in sum.most.iter_mut().zip([100, 1000, 4000]) {
                *sum += if at < most { times } else { 0 };
            }
        }
        sum
    }
}

/// The kind of a branch to `to`.
fn kind(to: u64, [x16, x17]: [u64; 2]) -> usize {
    // Without a tag or a signature above it.
    let is = |x: u64| (x ^ to) << 17 == 0;
    [is(x17), is(x16)].iter().position(|&is| is).unwrap_or(2)
}

#[cfg(target_os = "none")]
pub(crate) use on::*;

#[cfg(target_os = "none")]
mod on {
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    use el1::Place;
    use runtime::{Frame, Left};
    use state::Vcpu;
    use unit::{Home, Stub};

    use super::{Callers, JUMPS, KINDS, OFTEN, kind};
    use crate::lock::Lock;
    use crate::vcpus::El;
    use crate::{host, log, percpu, start, x86};

    static CALLERS: Lock<Callers> = Lock::new(Callers::new());

    /// Of each vCPU: how many of its jumps are still to be seen, and when the next begin to be.
    static TURNS: [(AtomicU32, AtomicU64); abi::MAX_CPUS as usize] =
        [const { (AtomicU32::new(0), AtomicU64::new(0)) }; abi::MAX_CPUS as usize];

    /// The masks of the lookup tables, which are 0 while a vCPU's jumps are seen: then it looks at the first entry only, which is
    /// good for its own address as ever.
    #[derive(Clone, Copy)]
    pub(crate) struct Masks(u64, u64);

    /// Before a vCPU goes on in code.
    pub(crate) fn before(vcpu: &mut Vcpu) -> Option<Masks> {
        if El::of(vcpu.private.ctx) != El::El0 {
            return None;
        }
        let (left, next) = &TURNS[percpu::me().number as usize];
        if left.load(Relaxed) == 0 {
            if x86::rdtsc() < next.load(Relaxed) {
                return None;
            }
            left.store(JUMPS, Relaxed);
        }
        let shown = &mut vcpu.shown;
        let masks = Masks(shown.lookup_mask, shown.second_mask);
        (shown.lookup_mask, shown.second_mask) = (0, 0);
        Some(masks)
    }

    /// When it has left it, with what [`before`] said. True if this was a jump that is told here.
    pub(crate) fn after(vcpu: &mut Vcpu, frame: &Frame, left: &Left, masks: Option<Masks>) -> bool {
        let Some(Masks(first, second)) = masks else {
            return false;
        };
        (vcpu.shown.lookup_mask, vcpu.shown.second_mask) = (first, second);
        let is_jump = matches!(left, Left::Stub(Stub::Lookup));
        if !is_jump || El::of(vcpu.private.ctx) != El::El0 {
            return false;
        }
        // Here every register is where the plan has it.
        let x = |number: usize| match host::plan().map.x[number] {
            Home::Reg(at) => frame.gpr[usize::from(at)],
            Home::Slot | Home::Smallest(_) => vcpu.cpu.x[number],
        };
        let to = frame.gpr[0];
        // The code that all programs share is at one address for all of them; the rest is one program's.
        let is_shared = (0x1_8000_0000..0x4_0000_0000).contains(&x(30));
        let program = if is_shared { 0 } else { Place::Ttbr0.get(vcpu) };
        CALLERS
            .lock()
            .add(x(30) ^ program << 20, kind(to, [x(16), x(17)]), to);

        let (left, next) = &TURNS[percpu::me().number as usize];
        left.store(left.load(Relaxed) - 1, Relaxed);
        if left.load(Relaxed) == 0 {
            next.store(x86::rdtsc() + start::boot().tsc_hz / 50, Relaxed);
        }
        true
    }

    pub(crate) fn tell() {
        let callers = CALLERS.lock();
        let share = |part: u64, all: u64| part as f64 * 100.0 / all.max(1) as f64;
        for (number, name) in KINDS.iter().enumerate() {
            let sum = callers.sum(number);
            let [often, theirs, of_one] = sum.often;
            let again = sum.jumps - sum.callers;
            log::log!(
                "counts: EL0's jumps {name}: {} seen, from {} callers; {often} callers with {OFTEN} or more have {:.1} % of them, and {:.1} % of those are of callers that always go to one place",
                sum.jumps,
                sum.callers,
                share(theirs, sum.jumps),
                share(of_one, theirs)
            );
            log::log!(
                "counts: EL0's jumps {name}: of a caller's later ones {:.1} % go where its first did, {:.1} % where the one before did; the first 100, 1000, 4000 callers have {:.1}, {:.1}, {:.1} %",
                share(sum.as_first, again),
                share(sum.as_last, again),
                share(sum.most[0], sum.jumps),
                share(sum.most[1], sum.jumps),
                share(sum.most[2], sum.jumps)
            );
        }
        log::log!(
            "counts: EL0's jumps of callers without room: {}",
            callers.lost
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_caller_that_always_goes_to_one_place_is_told_from_one_that_changes() {
        let mut callers = Callers::new();
        for time in 0..10 {
            callers.add(0x1000, 0, 0x8000);
            callers.add(0x2000, 0, 0x9000 + time / 5 * 0x100);
            callers.add(0x2000, 1, 0xa000);
        }
        callers.add(0x3000, 0, 0x8000);
        let sum = callers.sum(0);
        let expected = Sum {
            callers: 3,
            jumps: 21,
            often: [2, 20, 10],
            as_first: 9 + 4,
            as_last: 9 + 8,
            most: [21; 3],
        };
        assert_eq!(sum, expected);
        assert_eq!(callers.sum(1).often, [1, 10, 10]);
        assert_eq!(callers.lost, 0);
    }

    #[test]
    fn callers_without_room_are_counted() {
        let mut callers = Callers::new();
        for caller in 1..=2 * CALLERS as u64 {
            callers.add(caller * 4, 2, 0x8000);
        }
        let there = callers.sum(2).callers;
        assert!(there > CALLERS as u64 * 9 / 10);
        assert_eq!(there + callers.lost, 2 * CALLERS as u64);
    }

    #[test]
    fn a_tag_or_a_signature_in_the_register_changes_no_kind() {
        let to = 0x1_8123_4560;
        assert_eq!(kind(to, [0, to | 0x1234 << 48]), 0);
        assert_eq!(kind(to, [to, 0]), 1);
        assert_eq!(kind(to, [to + 4, to - 4]), 2);
    }
}
