//! The host's CPU with its words replaced, in the instruction tests.

use std::ops::Range;
use std::ptr;
use std::time::Duration;

use a64::{Inst, decode};
use a64_tests::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use inplace::OTHER;
use runtime::{Access, Memory, Undone};
use state::Vcpu;

use super::by_other_means::Hand;
use super::cpu::{Guest, Run, Stop, UNALIGNED};
use super::patches::{Code, Met, Patches, fetch_again};
use super::vm::{Rights, Vm};
use crate::Error;
use crate::limit::Limit;
use crate::memory::PAGE;

/// Bytes of the page that the words are on.
const CODE: u64 = 1 << 14;
/// Bytes for the save area and stubs behind it. A case has few.
const STUBS: u64 = 1 << 16;
const STUBS_AT: u64 = CODE_AT + CODE;
/// How long one run may take. Every real one is far quicker, even where other work holds it up.
const LIMIT: Duration = Duration::from_secs(5);
/// `BRK #0`, which stands wherever there is no word of the case.
const BRK: u32 = 0xd420_0000;
/// ESR for a `BRK`, but for its number; and for an access that is not aligned, but for WnR.
const BREAKPOINT: u32 = 0x3c << 26 | 1 << 25;
const MISALIGNED: u32 = 0x24 << 26 | 1 << 25 | UNALIGNED;

/// Runs instruction cases on this CPU, in a virtual machine, as their addresses are more than some
/// kernels give a process. Whoever runs it needs `/dev/kvm`.
pub struct Tester {
    vm: Vm,
    patches: Patches<Parts>,
    window: *mut u8,
    limit: Limit,
    /// See [`Tester::stop_in_stubs`].
    stop_at: Option<usize>,
    stopped: bool,
    /// See [`Tester::load_through`].
    loads_through: bool,
    /// See [`Tester::store_whole`].
    stores_whole: bool,
}

/// The machine's memory that code is in, as this process has it.
struct Parts {
    code: *mut u8,
    stubs: *mut u8,
}

impl Parts {
    fn place(&self, at: u64) -> *mut u8 {
        let within = |range: Range<u64>| range.contains(&at).then(|| (at - range.start) as usize);
        if let Some(offset) = within(CODE_AT..CODE_AT + CODE) {
            self.code.wrapping_add(offset)
        } else if let Some(offset) = within(STUBS_AT..STUBS_AT + STUBS) {
            self.stubs.wrapping_add(offset)
        } else {
            unreachable!("no code of a case is at {at:#x}")
        }
    }
}

impl Code for Parts {
    fn word(&self, at: u64) -> u32 {
        // SAFETY: the machine's memory, which lives as long as the `Tester`; nothing runs in it now.
        unsafe { self.place(at).cast::<u32>().read_volatile() }
    }

    fn write(&self, at: u64, words: &[u32]) -> Result<(), Error> {
        for (word, at) in words.iter().zip((at..).step_by(4)) {
            // SAFETY: as above.
            unsafe { self.place(at).cast::<u32>().write_volatile(*word) };
        }
        // The machine forgets what it has fetched on its own way in.
        fetch_again(self.place(at) as u64, 4 * words.len() as u64);
        Ok(())
    }

    fn saved(&self, at: u64) -> u64 {
        // SAFETY: as above.
        unsafe { self.place(at).cast::<u64>().read_volatile() }
    }
}

impl Tester {
    /// # Errors
    /// What the system says, for one that this user may not use `/dev/kvm`.
    pub fn new() -> Result<Tester, Error> {
        let window = WINDOW_AT..WINDOW_AT + WINDOW_BYTES as u64;
        let area = STUBS_AT..STUBS_AT + STUBS;
        let run = area.start + PAGE as u64;
        let mut vm = Vm::new(WINDOW_BYTES as u64 + CODE + STUBS)?;
        vm.give(window, Rights::ReadWrite);
        vm.give(CODE_AT..CODE_AT + CODE, Rights::Run);
        vm.give(area.start..run, Rights::ReadWrite);
        vm.give(run..area.end, Rights::Run);
        vm.give_again(WINDOW_AT..WINDOW_AT + WINDOW_BYTES as u64, OTHER);
        vm.give_again(CODE_AT..CODE_AT + CODE, OTHER);
        let parts = Parts {
            code: vm.place(CODE_AT, CODE as usize),
            // The parts lie one behind the other.
            stubs: vm.place(STUBS_AT, PAGE),
        };
        parts.write(CODE_AT, &[BRK; CODE as usize / 4])?;
        Ok(Tester {
            limit: Limit::new(LIMIT, vm.interrupter())?,
            window: vm.place(WINDOW_AT, WINDOW_BYTES),
            patches: Patches::new(parts, area),
            vm,
            stop_at: None,
            stopped: false,
            loads_through: false,
            stores_whole: false,
        })
    }

    /// Stops every run before word `index` of the first stub it comes to, or of that for the loop around the
    /// word, and has it leave the stub from there and go on: what an interruption at that word does. `None` stops
    /// nowhere.
    pub fn stop_in_stubs(&mut self, index: Option<usize>) {
        self.stop_at = index;
        self.stopped = false;
    }

    /// Has every load that can have one go through a stub that reads the other view of the memory, as if it had
    /// hit a copy of code.
    pub fn load_through(&mut self, on: bool) {
        self.loads_through = on;
    }

    /// Has every STP of two X registers that can have one go through a stub that does it in one step.
    pub fn store_whole(&mut self, on: bool) {
        self.stores_whole = on;
    }

    /// Whether any run was stopped so since [`Tester::stop_in_stubs`].
    #[must_use]
    pub fn has_stopped(&self) -> bool {
        self.stopped
    }

    fn end(&mut self, words: &[u32]) -> Result<Outcome, Error> {
        let code = CODE_AT..CODE_AT + 4 * words.len() as u64;
        self.patches.follow_fpcr(self.vm.guest().state.fpcr)?;
        self.patches.changed(code.clone())?;
        if self.loads_through {
            self.patches.load_through(code.clone())?;
        }
        if self.stores_whole {
            self.patches.store_whole(code.clone())?;
        }
        let mut stop_at = self.stop_at;
        // The word of a stub that a trap stands for now, and its address.
        let mut trap: Option<(u64, u32)> = None;
        let mut hand = Hand::new();
        // Such a stub is there from the start.
        if let (true, Some(index), Some((at, len))) = (
            self.loads_through || self.stores_whole,
            stop_at,
            self.patches.newest(),
        ) && index < len
        {
            trap = Some(self.stop_at(at + 4 * index as u64)?);
            stop_at = None;
        }
        loop {
            // SAFETY: a machine's guest reaches the machine's memory alone.
            let mut stop = unsafe { self.vm.run()? };
            if stop == Stop::Lost {
                if self.limit.is_over() {
                    self.catch(words.len())?;
                    return Ok(Outcome::Endless);
                }
                continue;
            }
            if let Some((at, word)) = trap
                && self.vm.guest().state.pc == at
            {
                self.patches.code.write(at, &[word])?;
                trap = None;
                self.stopped = true;
                stop = Stop::Interrupted;
            }
            // SAFETY: as above.
            let goes_through = unsafe { self.patches.leave(&mut self.vm)? };
            let state = &mut self.vm.guest().state;
            if !code.contains(&state.pc) {
                return Ok(Outcome::Done);
            }
            let word = words[(state.pc - code.start) as usize / 4];
            match stop {
                Stop::Interrupted | Stop::Lost => {}
                Stop::Undefined => match self.patches.meet(state.pc)? {
                    Met::Replaced => {
                        let stub = self.patches.newest();
                        if let (Some(index), Some((at, len))) = (stop_at, stub)
                            && index < len
                        {
                            trap = Some(self.stop_at(at + 4 * index as u64)?);
                            stop_at = None;
                        }
                    }
                    Met::Trap(word) if hand.operate(state, word) => {
                        self.patches.follow_fpcr(state.fpcr)?;
                    }
                    Met::Trap(word) if maintain(state, word) => {}
                    Met::Trap(_) => return Ok(Outcome::Undefined),
                },
                Stop::Breakpoint => {
                    return Ok(Outcome::Exception(BREAKPOINT | word >> 5 & 0xffff));
                }
                Stop::Call => return Ok(Outcome::Undefined),
                Stop::Fault { syndrome, .. } if goes_through || syndrome & 0x3f == UNALIGNED => {
                    // The chip does an access inside 16 bytes. This CPU doesn't. And a stub that goes through the other view
                    // faults at another address than its load, which is found by hand.
                    let window = &mut CaseWindow(self.window);
                    match hand.access(state, word, window) {
                        Ok(()) if syndrome & 0x3f != UNALIGNED => {
                            unreachable!(
                                "{word:#010x} can't read the other view, but its memory is there"
                            )
                        }
                        Ok(()) if hand.has_exclusive() => self.patches.see_clrex()?,
                        Ok(()) => {}
                        Err(Undone::Fault(Access { va, write })) => {
                            return Ok(Outcome::Fault { va, write });
                        }
                        Err(Undone::Unaligned(Access { write, .. })) => {
                            let syndrome = MISALIGNED | u32::from(write) << 6;
                            return Ok(Outcome::Exception(syndrome));
                        }
                        Err(Undone::Unknown) => return Ok(Outcome::Undefined),
                    }
                }
                Stop::Fault { va, syndrome } => {
                    // An atomic one is told as a store, and the stub of a store may begin with a load.
                    let stores = decode(word).access().is_some_and(|access| access.store);
                    let write = stores || syndrome >> 6 & 1 != 0;
                    return Ok(Outcome::Fault { va, write });
                }
            }
        }
    }

    /// Puts a trap at this word of a stub, and gives its address and what was there.
    fn stop_at(&self, at: u64) -> Result<(u64, u32), Error> {
        let word = self.patches.code.word(at);
        self.patches.code.write(at, &[BRK])?;
        Ok((at, word))
    }

    /// Stops a guest that goes round and round: every word becomes a trap.
    fn catch(&mut self, words: usize) -> Result<(), Error> {
        self.patches.code.write(CODE_AT, &vec![BRK; words])?;
        let stubs = [BRK; STUBS as usize / 4 - PAGE / 4];
        self.patches.code.write(STUBS_AT + PAGE as u64, &stubs)?;
        // SAFETY: a machine's guest reaches the machine's memory alone.
        while unsafe { self.vm.run()? } == Stop::Lost {}
        Ok(())
    }
}

/// The case's window as this process has it. The case does not run while its memory is accessed.
struct CaseWindow(*mut u8);

impl CaseWindow {
    /// Where the bytes at `va` are.
    ///
    /// # Errors
    /// The first address that is outside.
    fn place(&self, va: u64, bytes: usize) -> Result<*mut u8, u64> {
        let window = WINDOW_AT..WINDOW_AT + WINDOW_BYTES as u64;
        let mut addresses = (va..).take(bytes);
        match addresses.find(|at| !window.contains(at)) {
            Some(outside) => Err(outside),
            None => Ok(self.0.wrapping_add((va - window.start) as usize)),
        }
    }
}

impl Memory for CaseWindow {
    fn read(&mut self, _: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        let from = self.place(va, to.len())?;
        // SAFETY: inside the window, which nothing else accesses now.
        unsafe { ptr::copy_nonoverlapping(from, to.as_mut_ptr(), to.len()) };
        Ok(())
    }

    fn write(&mut self, _: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        let to = self.place(va, from.len())?;
        // SAFETY: as in `read`.
        unsafe { ptr::copy_nonoverlapping(from.as_ptr(), to, from.len()) };
        Ok(())
    }

    fn exchange(
        &mut self,
        _: &Vcpu,
        va: u64,
        bytes: usize,
        old: u128,
        new: u128,
    ) -> Result<u128, Undone> {
        let at = self
            .place(va, bytes)
            .map_err(|va| Undone::Fault(Access { va, write: true }))?;
        // SAFETY: as in `read`; the window begins and ends on a multiple of 16.
        Ok(unsafe { runtime::exchange(at, bytes, old, new) })
    }
}

/// Caches: nothing to see for a case.
fn maintain(state: &mut State, word: u32) -> bool {
    let known = matches!(decode(word), Inst::Sys { op, .. } if op.op1() == 3 && op.crn() == 7);
    if known {
        state.pc += 4;
    }
    known
}

impl Machine for Tester {
    fn run(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>) -> Outcome {
        assert_eq!(
            (state.pc, memory.at),
            (CODE_AT, WINDOW_AT),
            "a case at other addresses"
        );
        // SAFETY: the window is the machine's memory, as long as this, and the machine does not run.
        unsafe { ptr::copy_nonoverlapping(memory.bytes.as_ptr(), self.window, WINDOW_BYTES) };
        self.patches.clear();
        let before = *state;
        *self.vm.guest() = Guest {
            state: before,
            lent: 0,
        };
        self.limit.turn();
        let written = self.patches.code.write(CODE_AT, words);
        let result = written.and_then(|()| self.end(words));
        self.limit.turn();
        let outcome = result.unwrap_or_else(|error| unreachable!("the machine broke: {error}"));
        *state = self.vm.guest().state;
        if matches!(outcome, Outcome::Fault { .. })
            && let Some(&word) = words.get((state.pc - CODE_AT) as usize / 4)
        {
            // ARM lets a load that faults have changed the registers it loads, and one of several
            // vector registers does. The recorder leaves them out in the same way.
            let defs = decode(word).defs();
            for n in (0..32).filter(|&n| defs.v >> n & 1 != 0) {
                state.v[n] = before.v[n];
            }
        }
        // SAFETY: as above.
        unsafe { ptr::copy_nonoverlapping(self.window, memory.bytes.as_mut_ptr(), WINDOW_BYTES) };
        let cleared = self.patches.code.write(CODE_AT, &vec![BRK; words.len()]);
        assert!(cleared.is_ok(), "the words can't be taken away");
        outcome
    }
}
