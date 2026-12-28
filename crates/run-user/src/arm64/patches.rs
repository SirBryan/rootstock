//! The words that were replaced in the guest's code, and the stubs that some of them lead to.

use std::arch::asm;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs::File;
use std::ops::Range;
use std::os::unix::fs::FileExt;

use a64::{ExcOp, Inst, SysReg, decode};
use a64_tests::State;
use inplace::{
    Fate, Guest as Kind, LOOP_WORDS, OTHER, Place, Restore, Stub, Tags, Thread, Way, call,
    is_check, load_through, loop_around, save, silent, vet,
};

use super::by_other_means::clears;
use super::cpu::{Guest, Run, Stop};
use crate::Error;
use crate::memory::{Mapping, PAGE};

/// Undefined on every CPU, for ever.
const UDF: u32 = 0;
const NOP: u32 = 0xd503_201f;
/// `BRK #0`.
const BRK: u32 = 0xd420_0000;
/// The bits of FPCR that an ARMv8.0 CPU has: AHP, DN, FZ and the rounding.
const CPUS_FPCR: u32 = 0x07c0_0000;

/// Pointers as macOS has them: a program's own may have tags, but not those to code.
const KIND: Kind = Kind {
    thread: Thread::Memory,
    code_tags: Tags {
        low: false,
        high: false,
    },
    data_tags: Tags {
        low: true,
        high: false,
    },
    // `Patches::follow_fpcr` lets the CPU do its reads.
    same_fpcr: false,
    // `Patches::see_clrex` looks for them.
    sees_clrex: false,
    has_other_view: false,
    whole_stores: false,
    kernel: None,
};

/// The memory that code and stubs are in, as this process reaches it. Every address is one of the
/// guest's.
pub(crate) trait Code {
    /// A word of code that the guest has there.
    fn word(&self, at: u64) -> u32;
    /// Writes code, whatever the guest may do with the page, and lets the CPU see it.
    ///
    /// # Errors
    /// What the system says.
    fn write(&self, at: u64, words: &[u32]) -> Result<(), Error>;
    /// 8 bytes of the save area, at a multiple of 8.
    fn saved(&self, at: u64) -> u64;
}

/// This process's own memory.
pub(crate) struct Own {
    /// Writing through it is not held up by a page's rights, so that the guest's code stays read-only.
    memory: File,
    area: Mapping,
}

impl Own {
    /// With room for the save area and stubs at `area`, whole pages that must be free.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn new(area: Range<u64>) -> Result<Own, Error> {
        let mapping = Mapping::reserved(area.clone())?;
        let open = |range: Range<u64>, rights| {
            let len = (range.end - range.start) as usize;
            // SAFETY: pages of the mapping just made, which nothing points into.
            if unsafe { libc::mprotect(range.start as *mut c_void, len, rights) } != 0 {
                return Err(Error::last("room for stubs", len));
            }
            Ok(())
        };
        let page = PAGE as u64;
        open(
            area.start..area.start + page,
            libc::PROT_READ | libc::PROT_WRITE,
        )?;
        open(
            area.start + page..area.end,
            libc::PROT_READ | libc::PROT_EXEC,
        )?;
        let memory = File::options()
            .read(true)
            .write(true)
            .open("/proc/self/mem")
            .map_err(|error| Error::System {
                attempt: "opening this process's memory",
                bytes: 0,
                error,
            })?;
        Ok(Own {
            memory,
            area: mapping,
        })
    }
}

impl Own {
    /// Has the stubs of calls go to `to`.
    pub(crate) fn take_calls(&self, to: u64) {
        let at = (self.area.start() + save::CALL as u64) as *mut u64;
        // SAFETY: a word of the save area, which no reference points into.
        unsafe { at.write_volatile(to) };
    }
}

impl Code for Own {
    fn word(&self, at: u64) -> u32 {
        // SAFETY: the callers name code that the guest may run, and so read.
        unsafe { (at as *const u32).read_volatile() }
    }

    fn write(&self, at: u64, words: &[u32]) -> Result<(), Error> {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.memory
            .write_all_at(&bytes, at)
            .map_err(|error| Error::System {
                attempt: "replacing code",
                bytes: bytes.len(),
                error,
            })?;
        fetch_again(at, bytes.len() as u64);
        Ok(())
    }

    fn saved(&self, at: u64) -> u64 {
        // SAFETY: a word of the save area, which only the guest's stubs change, and they don't run now.
        unsafe { (at as *const u64).read_volatile() }
    }
}

/// Lets the CPU see the code that was written to the `bytes` at `at`, which this process has mapped.
pub(crate) fn fetch_again(at: u64, bytes: u64) {
    // The least that a line of an ARM cache has is 16 bytes.
    for line in (at & !15..at + bytes).step_by(16) {
        // SAFETY: it changes nothing but caches; the address is mapped by the caller's word.
        unsafe { asm!("dc cvau, {}", in(reg) line, options(nostack, preserves_flags)) };
    }
    // SAFETY: a barrier.
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    for line in (at & !15..at + bytes).step_by(16) {
        // SAFETY: as above.
        unsafe { asm!("ic ivau, {}", in(reg) line, options(nostack, preserves_flags)) };
    }
    // SAFETY: barriers.
    unsafe { asm!("dsb ish", "isb", options(nostack, preserves_flags)) };
}

/// What was done to one word.
struct Patch {
    /// What the guest has there.
    word: u32,
    /// What is there instead.
    new: u32,
    /// The stub that a branch leads to, and its address: that of the word, or of the loop that begins here.
    stub: Option<(Box<Stub<LOOP_WORDS>>, u64)>,
}

/// What a word that the CPU could not do has become.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Met {
    /// The guest can go on at the same address.
    Replaced,
    /// It is to be done by other means, or is undefined. This is the guest's word.
    Trap(u32),
}

fn reads_fpcr(word: u32) -> bool {
    matches!(decode(word), Inst::Mrs { reg, .. } if reg == SysReg::FPCR)
}

/// The replaced words of one guest, and its stubs.
pub(crate) struct Patches<C> {
    pub(crate) code: C,
    /// Pages in this order: the save area, room to finish a stub in, stubs.
    area: Range<u64>,
    /// How far the stubs go.
    next: u64,
    by_address: BTreeMap<u64, Patch>,
    /// Those on pages that the guest may not run now. The guest's own word is there.
    resting: BTreeMap<u64, Patch>,
    /// The guest's address for each stub's.
    by_stub: BTreeMap<u64, u64>,
    /// See [`Patches::see_clrex`].
    sees_clrex: bool,
    /// See [`Patches::follow_fpcr`].
    same_fpcr: bool,
    /// The pages with code that was scanned.
    scanned: BTreeSet<u64>,
}

impl<C: Code> Patches<C> {
    /// With room at `area`, within a branch's reach of the code: a page to read and write, and at least
    /// two to run.
    pub(crate) fn new(code: C, area: Range<u64>) -> Patches<C> {
        Patches {
            code,
            next: area.start + 2 * PAGE as u64,
            area,
            by_address: BTreeMap::new(),
            resting: BTreeMap::new(),
            by_stub: BTreeMap::new(),
            sees_clrex: false,
            same_fpcr: true,
            scanned: BTreeSet::new(),
        }
    }

    /// Forgets everything, and has all the room again.
    pub(crate) fn clear(&mut self) {
        self.by_address.clear();
        self.resting.clear();
        self.by_stub.clear();
        self.sees_clrex = false;
        self.same_fpcr = true;
        self.scanned.clear();
        self.next = self.area.start + 2 * PAGE as u64;
    }

    /// Looks at the word at `pc`, at which the CPU stopped with an undefined instruction, or will not.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn meet(&mut self, pc: u64) -> Result<Met, Error> {
        if let Some(patch) = self.by_address.get(&pc) {
            return Ok(Met::Trap(patch.word));
        }
        let word = self.code.word(pc);
        let fate = if self.checks(pc) {
            Fate::Word(NOP)
        } else {
            vet(word, &KIND)
        };
        let (new, stub) = match fate {
            Fate::Same | Fate::Trap if !self.is_silent(word) => return Ok(Met::Trap(word)),
            Fate::Same | Fate::Trap => (UDF, None),
            Fate::Word(new) => (new, None),
            Fate::Stub(stub) => {
                let borrows = stub.borrows();
                let widened = stub.widened().map(Box::new);
                let placed = match widened {
                    Some(stub) => self.place(pc, &stub)?.map(|(at, new)| (new, stub, at)),
                    None => None,
                };
                let Some((new, stub, at)) = placed else {
                    // It would be right all the same to do it by other means, if there were any.
                    return Ok(Met::Trap(word));
                };
                if borrows {
                    self.take_loop(pc)?;
                }
                (new, Some((stub, at)))
            }
        };
        // The loop may begin with this word.
        if !self.by_address.contains_key(&pc) {
            self.replace(pc, Patch { word, new, stub })?;
        }
        Ok(Met::Replaced)
    }

    /// Has every load at `range` that can have one get a stub that goes through the other view of what it reads.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn load_through(&mut self, range: Range<u64>) -> Result<(), Error> {
        let kind = Kind {
            has_other_view: true,
            ..KIND
        };
        for pc in range.step_by(4) {
            let word = self.word(pc);
            let stub = load_through(word, &kind, pc).and_then(|stub| stub.widened());
            if let Some(stub) = stub.map(Box::new)
                && let Some((at, new)) = self.place(pc, &stub)?
            {
                let stub = Some((stub, at));
                self.replace(pc, Patch { word, new, stub })?;
            }
        }
        Ok(())
    }

    /// Has every STP of two X registers at `range`, but those to the stack, get a stub that does it in one step.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn store_whole(&mut self, range: Range<u64>) -> Result<(), Error> {
        let kind = Kind {
            whole_stores: true,
            ..KIND
        };
        for pc in range.step_by(4) {
            let word = self.word(pc);
            if let (Fate::Same, Fate::Stub(stub)) = (vet(word, &KIND), vet(word, &kind))
                && let Some(stub) = stub.widened().map(Box::new)
                && let Some((at, new)) = self.place(pc, &stub)?
            {
                let stub = Some((stub, at));
                self.replace(pc, Patch { word, new, stub })?;
            }
        }
        Ok(())
    }

    /// Has the `SVC` at `pc` branch to a stub that goes to the address at [`save::CALL`], if there is room for one.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn call_by_stub(&mut self, pc: u64) -> Result<(), Error> {
        let word = self.word(pc);
        if let (Inst::Exc { op: ExcOp::Svc, .. }, Some(stub)) =
            (decode(word), call().widened().map(Box::new))
            && let Some((at, new)) = self.place(pc, &stub)?
        {
            let stub = Some((stub, at));
            self.replace(pc, Patch { word, new, stub })?;
        }
        Ok(())
    }

    /// The address behind the word that `pc` is in the stub of, or `pc`.
    pub(crate) fn behind(&self, pc: u64) -> u64 {
        self.stub_at(pc).map_or(pc, |(_, _, of)| of + 4)
    }

    fn replace(&mut self, pc: u64, patch: Patch) -> Result<(), Error> {
        self.code.write(pc, &[patch.new])?;
        if let Some((_, at)) = &patch.stub {
            self.by_stub.insert(*at, pc);
        }
        self.by_address.insert(pc, patch);
        Ok(())
    }

    /// Puts the loop around the word at `pc` into a stub, if it can be done whole and is not in one yet. What its first
    /// word had before is not used any more.
    fn take_loop(&mut self, pc: u64) -> Result<(), Error> {
        let page = pc & !(PAGE as u64 - 1);
        let Some(found) = loop_around(&self.page(page), (pc - page) as usize / 4, &KIND, |_| false)
        else {
            return Ok(());
        };
        let first = page + 4 * found.words.start as u64;
        if self.is_taken(first) {
            return Ok(());
        }
        let word = self.word(first);
        if let Some((at, new)) = self.place(first, &found.stub)? {
            let stub = Some((Box::new(found.stub), at));
            self.replace(first, Patch { word, new, stub })?;
        }
        Ok(())
    }

    /// Whether a loop begins at `pc` that has a stub.
    fn is_taken(&self, pc: u64) -> bool {
        let patch = self.by_address.get(&pc);
        patch.is_some_and(|patch| patch.stub.as_ref().is_some_and(|(stub, _)| stub.is_loop()))
    }

    /// The guest's words of the page at `page`.
    fn page(&self, page: u64) -> Vec<u32> {
        (page..page + PAGE as u64)
            .step_by(4)
            .map(|at| self.word(at))
            .collect()
    }

    /// Whether the word at `pc` only checks an authentication, by the others on its page.
    fn checks(&self, pc: u64) -> bool {
        if !matches!(decode(self.word(pc)), Inst::Xpac { .. }) {
            return false;
        }
        let page = pc & !(PAGE as u64 - 1);
        is_check(&self.page(page), (pc - page) as usize / 4)
    }

    /// Writes a stub for the word at `pc`: its address, and the branch to it. `None`: there is no room.
    fn place(&mut self, pc: u64, stub: &Stub<LOOP_WORDS>) -> Result<Option<(u64, u32)>, Error> {
        let place = Place {
            at: self.next,
            of: pc,
            save: self.area.start,
        };
        let end = self.next + 4 * stub.len() as u64;
        let words: Option<Vec<u32>> = (0..stub.len()).map(|i| stub.word(i, &place)).collect();
        let branch = inplace::branch(place.at.wrapping_sub(pc) as i64);
        let (Some(words), Some(branch), true) = (words, branch, end <= self.area.end) else {
            return Ok(None);
        };
        self.code.write(place.at, &words)?;
        self.next = end;
        Ok(Some((place.at, branch)))
    }

    /// Looks for the words among the code at `range` that this CPU would do otherwise than the guest's
    /// without telling. What only looks like one, a constant between functions, is replaced too.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn scan(&mut self, range: Range<u64>) -> Result<(), Error> {
        let page = PAGE as u64;
        let first = range.start & !(page - 1);
        self.scanned.extend((first..range.end).step_by(PAGE));
        for pc in range.step_by(4) {
            let word = self.code.word(pc);
            if self.is_silent(word) && !self.by_address.contains_key(&pc) {
                self.meet(pc)?;
            }
        }
        Ok(())
    }

    fn is_silent(&self, word: u32) -> bool {
        silent(word) && !(self.same_fpcr && reads_fpcr(word)) || self.sees_clrex && clears(word)
    }

    /// From now on every `CLREX` traps, as an exclusive load was done by hand, which the CPU's own can't
    /// clear. Such loads are not aligned, and most programs have none.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn see_clrex(&mut self) -> Result<(), Error> {
        if self.sees_clrex {
            return Ok(());
        }
        self.sees_clrex = true;
        self.scan_again()
    }

    /// The guest's FPCR is this now. Its writes trap, and the CPU's own has the same bits, so that the guest reads it
    /// there, as the C library does for each sum of `long double`s. Once it has a bit that the CPU has no room for, all
    /// reads trap from then on.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn follow_fpcr(&mut self, fpcr: u32) -> Result<(), Error> {
        if !self.same_fpcr || fpcr & !CPUS_FPCR == 0 {
            return Ok(());
        }
        self.same_fpcr = false;
        self.scan_again()
    }

    /// Looks for words among all code that are silent only now.
    fn scan_again(&mut self) -> Result<(), Error> {
        for page in std::mem::take(&mut self.scanned) {
            self.scan(page..page + PAGE as u64)?;
        }
        Ok(())
    }

    /// Forgets what was done to the code at `range`, which is no longer there.
    pub(crate) fn forget(&mut self, range: Range<u64>) {
        self.scanned.retain(|page| !range.contains(page));
        self.resting.retain(|pc, _| !range.contains(pc));
        self.retain(range, |_, _, _| false);
    }

    /// Nothing runs on the pages at `range` until [`Patches::runs`] names them again. They are the guest's to change and to
    /// move now, and have its own words.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn rests(&mut self, range: Range<u64>) -> Result<(), Error> {
        self.scanned.retain(|page| !range.contains(page));
        for (pc, patch) in self.by_address.extract_if(range, |_, _| true) {
            if self.code.word(pc) == patch.new {
                self.code.write(pc, &[patch.word])?;
            }
            if let Some((_, at)) = &patch.stub {
                self.by_stub.remove(at);
            }
            self.resting.insert(pc, patch);
        }
        Ok(())
    }

    /// The guest may run the pages at `range`, whose words may be new. Those that aren't are replaced as before, so that a
    /// program that opens its code to writes again and again needs no more stubs for it.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn runs(&mut self, range: Range<u64>) -> Result<(), Error> {
        let resting: Vec<_> = self
            .resting
            .extract_if(range.clone(), |_, _| true)
            .collect();
        for (pc, patch) in resting {
            if self.code.word(pc) == patch.word {
                self.replace(pc, patch)?;
            }
        }
        self.changed(range)
    }

    /// Looks again at code at `range` that the guest may have changed.
    ///
    /// # Errors
    /// What the system says.
    pub(crate) fn changed(&mut self, range: Range<u64>) -> Result<(), Error> {
        self.retain(range.clone(), |code, pc, patch| code.word(pc) == patch.new);
        self.scan(range)
    }

    /// The stubs' room is not used again: programs that make code are few.
    fn retain(&mut self, range: Range<u64>, stays: impl Fn(&C, u64, &Patch) -> bool) {
        let gone: Vec<u64> = self
            .by_address
            .range(range)
            .filter(|&(&pc, patch)| !stays(&self.code, pc, patch))
            .map(|(&pc, _)| pc)
            .collect();
        for pc in gone {
            if let Some((_, at)) = self.by_address.remove(&pc).and_then(|patch| patch.stub) {
                self.by_stub.remove(&at);
            }
        }
    }

    /// The guest's word at `pc`, whatever is there now.
    pub(crate) fn word(&self, pc: u64) -> u32 {
        let patch = self.by_address.get(&pc);
        patch.map_or_else(|| self.code.word(pc), |patch| patch.word)
    }

    /// The address and the number of words of the last stub that was made, a loop's or a word's.
    pub(crate) fn newest(&self) -> Option<(u64, usize)> {
        let (&at, of) = self.by_stub.last_key_value()?;
        let (stub, _) = self.by_address.get(of)?.stub.as_ref()?;
        Some((at, stub.len()))
    }

    /// The stub that an address is in, its number in it, and the address of the word it is for.
    fn stub_at(&self, pc: u64) -> Option<(Box<Stub<LOOP_WORDS>>, usize, u64)> {
        let (&at, &of) = self.by_stub.range(..=pc).next_back()?;
        let (stub, _) = self.by_address.get(&of)?.stub.as_ref()?;
        let index = (pc - at) as usize / 4;
        (index < stub.len()).then(|| (stub.clone(), index, of))
    }

    /// Brings the guest out of a stub, if that is where it stopped, to the state before the word or
    /// behind it. Whether it was at a load [through the other view](Patches::load_through).
    ///
    /// # Errors
    /// What the system says.
    ///
    /// # Safety
    /// That of [`Run::run`].
    pub(crate) unsafe fn leave(&mut self, cpu: &mut impl Run) -> Result<bool, Error> {
        let guest = cpu.guest();
        let Some((stub, mut index, of)) = self.stub_at(guest.state.pc) else {
            return Ok(false);
        };
        let goes_through = stub.goes_through(index);
        if let Some(Way::Finish) = way(&stub, index, guest) {
            let place = Place {
                at: self.area.start + PAGE as u64,
                of,
                save: self.area.start,
            };
            // The instruction ends in a stop here.
            let words: Vec<u32> = (0..stub.len())
                .map(|i| {
                    let word = stub.word(i, &place).filter(|_| !stub.ends(index, i));
                    word.unwrap_or(BRK)
                })
                .collect();
            self.code.write(place.at, &words)?;
            cpu.guest().state.pc = place.at + 4 * index as u64;
            // An interruption can come again on the way.
            // SAFETY: the caller's word; the words are the stub's own.
            while matches!(unsafe { cpu.run()? }, Stop::Interrupted | Stop::Lost) {}
            index = (cpu.guest().state.pc - place.at) as usize / 4;
        }
        let guest = cpu.guest();
        // A program lets no interrupt in, and no second instruction is begun.
        if let Some(Way::Back(restore, words)) = way(&stub, index, guest) {
            self.restore(guest, &restore);
            guest.state.pc = of.wrapping_add_signed(4 * words);
        }
        Ok(goes_through)
    }

    /// Gives the guest back what a stub had borrowed.
    fn restore(&self, guest: &mut Guest, restore: &Restore) {
        let State { x, v, nzcv, .. } = &mut guest.state;
        if let Some(flags) = restore.flags() {
            *nzcv = x[usize::from(flags.0)] as u32;
        }
        if let Some(turned) = restore.turned() {
            x[usize::from(turned.0)] ^= OTHER;
        }
        if let Some(first) = restore.first() {
            x[usize::from(first.0)] = guest.lent;
        }
        for (register, n) in restore.others().iter().zip(0..) {
            let at = self.area.start + save::GENERAL as u64 + 8 * n;
            x[usize::from(register.0)] = self.code.saved(at);
        }
        for (register, n) in restore.vectors().iter().zip(0..) {
            let at = self.area.start + save::VECTOR as u64 + 16 * n;
            let [low, high] = [at, at + 8].map(|at| u128::from(self.code.saved(at)));
            v[usize::from(register.0)] = high << 64 | low;
        }
    }
}

/// The way out of `stub` for a guest that is before its word `index`.
fn way(stub: &Stub<LOOP_WORDS>, index: usize, guest: &Guest) -> Option<Way> {
    stub.leave(index, |register| {
        let x = guest.state.x.get(usize::from(register.0));
        x.copied().unwrap_or(0)
    })
}
