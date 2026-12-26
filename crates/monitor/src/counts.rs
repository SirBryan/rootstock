//! What a vCPU does besides running translated code, how often, and how long it takes: with the feature
//! `counts`, for whoever looks for what to make faster. Without it, nothing here is any code.
//!
//! All of a vCPU's time belongs to something. From [`left`] to the next [`enter`], it is that of the reason why
//! code was left, which [`about`] can say better than [`Left`] does, but for the parts that [`part`] was given.
//! From `enter` to `left` it is translated code's own, with the way in and out.
//!
//! So a line of the log for a reason, such as `TLBI VMALLE1`, is without its parts, such as `- a TLBI's work on the
//! units`, and all lines together are all of the time. What those reasons take that had parts, with these, is told in
//! lines that say so.
//!
//! The log gets the sum of all vCPUs when the ARM system switches itself off, and when a program asks for it
//! by the instruction `hlt #0x7a12`; `hlt #0x7a11` begins again from nothing. For a system whose programs don't,
//! it gets the sum since the start every 10 seconds, and with it the ARM instructions that Rust did the most for.
#[cfg(not(feature = "counts"))]
pub(crate) use off::*;
#[cfg(feature = "counts")]
pub(crate) use on::*;

/// What time went to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(not(feature = "counts"), expect(dead_code, reason = "only counted"))]
pub(crate) enum What {
    /// Translated code of EL0, or of EL1.
    Units(bool),
    /// A jump to an address that the unit does not know, and one that it can be linked to.
    Lookup,
    Link,
    Svc,
    Eret,
    Hvc,
    /// By their number.
    Read(u16),
    Write(u16),
    /// `TLBI`, `IC`, `DC` or `AT`, by its number.
    Maintain(u16),
    Dsb,
    Wfi,
    Pause,
    /// An instruction, or a part of it, that Rust does: on registers, and with memory. The first is also what
    /// an exception counts as that has no name here.
    Operate,
    Memory,
    /// A fault that a page was mapped for, one where the access is done by hand, and one that ARM has too.
    Filled,
    ByHand(Target),
    DataAbort,
    FloatFault,
    Interrupted,
    /// Parts of any of the above: asleep; finding a page of ARM code; copying it; translating; the
    /// reads of the translation file; what a `TLBI` does to the mappings, and to the units.
    Asleep,
    /// Other page tables that a unit went on with.
    Switch,
    CodePage,
    CopyCode,
    Compare,
    Translate,
    Stored,
    Unmap,
    Uncache,
}

/// Where an access that is done by hand goes: the GiB it is in, and above that the kind of memory that ARM's tables
/// say it is. The devices are below 4 GiB. What a device shares with ARM lies past the RAM, and is to be mapped: by
/// hand each access takes some 10 us.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Target(u16);

impl Target {
    pub(crate) fn new(pa: u64, memory: u8) -> Target {
        let kind = if memory & 0xf0 == 0 { memory >> 2 } else { 4 };
        Target((pa >> 30) as u16 & 0xfff | u16::from(kind) << 12)
    }
}

#[cfg(not(feature = "counts"))]
mod off {
    use super::What;
    use runtime::Left;

    pub(crate) fn enter() {}
    pub(crate) fn left(_: bool, _: &Left) {}
    pub(crate) fn short(_: bool, _: What) {}
    pub(crate) fn about(_: What) {}
    pub(crate) fn part<T>(_: What, run: impl FnOnce() -> T) -> T {
        run()
    }
    pub(crate) fn asked(_: u32) -> bool {
        false
    }
    pub(crate) fn tell() {}
}

#[cfg(feature = "counts")]
mod on {
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;
    use core::cell::Cell;
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

    use a64::{SysOp, SysReg};
    use runtime::{Host, Left, Peek, Reach, Translate, Undone};
    use state::{Cpu, Vcpu};
    use unit::{Ctx, Stub, Unit};

    use super::What;
    use crate::{heap, host, log, percpu, start, x86};

    /// Places for different things, more than there are.
    const SLOTS: usize = 512;
    /// Places for instructions that Rust does, or has a part in. Those that come when all are taken are not told.
    const WORDS: usize = 2048;
    /// What a [`Target`] says of the memory, a device's first.
    const KINDS: [&str; 5] = ["nGnRnE", "nGnRE", "nGRE", "GRE", "normal memory"];
    /// So many of them the log gets.
    const TOLD: usize = 30;
    const SECONDS: u64 = 10;

    /// What it is for, how often that came, and its cycles.
    type Slot = (AtomicU64, AtomicU64, AtomicU64);

    const fn empty() -> Slot {
        (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0))
    }

    /// One vCPU's. Only it writes, and any may read.
    struct Table {
        slots: [Slot; SLOTS],
        /// The same with the parts, for what had any.
        whole: [Slot; SLOTS],
        words: [Slot; WORDS],
        now: Cell<Now>,
    }

    // SAFETY: `now` is its own vCPU's alone.
    unsafe impl Sync for Table {}

    #[derive(Clone, Copy)]
    struct Now {
        what: What,
        since: u64,
        /// Cycles since then that went to parts.
        parts: u64,
    }

    static TABLES: [Table; abi::MAX_CPUS as usize] = [const {
        Table {
            slots: [const { empty() }; SLOTS],
            whole: [const { empty() }; SLOTS],
            words: [const { empty() }; WORDS],
            now: Cell::new(Now {
                what: What::Interrupted,
                since: 0,
                parts: 0,
            }),
        }
    }; abi::MAX_CPUS as usize];

    /// When the log gets the next sum, in cycles, or 0 before the first is due.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    /// Whether a program has asked for sums, so that they are its own.
    static ASKED: AtomicBool = AtomicBool::new(false);

    fn mine() -> &'static Table {
        &TABLES[percpu::me().number as usize]
    }

    /// A number other than 0 for each, and back.
    fn number(what: What) -> u64 {
        let (kind, detail) = match what {
            What::Units(el1) => (1, el1.into()),
            What::Lookup => (2, 0),
            What::Link => (3, 0),
            What::Svc => (4, 0),
            What::Eret => (5, 0),
            What::Hvc => (6, 0),
            What::Read(register) => (7, register),
            What::Write(register) => (8, register),
            What::Maintain(op) => (9, op),
            What::Dsb => (10, 0),
            What::Wfi => (12, 0),
            What::Pause => (13, 0),
            What::Operate => (14, 0),
            What::Memory => (15, 0),
            What::Filled => (16, 0),
            What::ByHand(target) => (17, target.0),
            What::DataAbort => (18, 0),
            What::FloatFault => (19, 0),
            What::Interrupted => (20, 0),
            What::Asleep => (21, 0),
            What::CodePage => (22, 0),
            What::CopyCode => (23, 0),
            What::Compare => (29, 0),
            What::Translate => (24, 0),
            What::Stored => (26, 0),
            What::Unmap => (27, 0),
            What::Uncache => (28, 0),
            What::Switch => (30, 0),
        };
        kind << 16 | u64::from(detail)
    }

    /// The field of PSTATE that an `MSR` of an immediate writes.
    fn field(register: u16) -> Option<&'static str> {
        let (op0, op1, op2) = (register >> 14, register >> 11 & 7, register & 7);
        match (op0, op1, op2) {
            (0, 0, 3) => Some("UAO"),
            (0, 0, 4) => Some("PAN"),
            (0, 0, 5) => Some("SPSel"),
            (0, 3, 1) => Some("SSBS"),
            (0, 3, 2) => Some("DIT"),
            (0, 3, 6) => Some("DAIFSet"),
            (0, 3, 7) => Some("DAIFClr"),
            _ => None,
        }
    }

    fn name(number: u64) -> alloc::string::String {
        use alloc::{format, string::String};
        let detail = number as u16;
        let register = |write| {
            let register = SysReg(detail);
            register
                .name(write)
                .map_or_else(|| format!("{register:?}"), String::from)
        };
        match number >> 16 {
            1 => format!("translated code of EL{detail}"),
            2 => "lookup".into(),
            3 => "link".into(),
            4 => "svc".into(),
            5 => "eret".into(),
            6 => "hvc".into(),
            7 => format!("mrs {}", register(false)),
            8 => match field(detail) {
                Some(field) => format!("msr {field}, #{}", detail >> 3 & 15),
                None => format!("msr {}", register(true)),
            },
            9 => {
                let op = SysOp(detail);
                op.name().map_or_else(|| format!("{op:?}"), String::from)
            }
            10 => "dsb".into(),
            12 => "wfi".into(),
            13 => "wfe, sev or yield".into(),
            14 => "an instruction's work on registers".into(),
            15 => "an instruction's accesses".into(),
            16 => "fault: mapped".into(),
            17 => format!(
                "fault: by hand, at {} GiB, {}",
                detail & 0xfff,
                KINDS[detail as usize >> 12]
            ),
            18 => "fault: the ARM system's".into(),
            19 => "fault of floating point".into(),
            20 => "interrupt".into(),
            21 => "- asleep".into(),
            22 => "- finding a page of code".into(),
            23 => "- copying a page of code".into(),
            24 => "- translating".into(),
            26 => "- reading the translation file".into(),
            27 => "- a TLBI's work on the mappings".into(),
            28 => "- a TLBI's work on the units".into(),
            29 => "- comparing the code programs share".into(),
            _ => "- changing the page tables behind a unit".into(),
        }
    }

    fn add(slots: &[Slot], number: u64, cycles: u64) {
        let first = (number ^ number >> 7 ^ number >> 14) as usize;
        let mut at = (first..first + slots.len()).map(|at| &slots[at % slots.len()]);
        let found = at.find(|slot| [0, number].contains(&slot.0.load(Relaxed)));
        let Some(slot) = found else { return };
        slot.0.store(number, Relaxed);
        slot.1.store(slot.1.load(Relaxed) + 1, Relaxed);
        slot.2.store(slot.2.load(Relaxed) + cycles, Relaxed);
    }

    impl Table {
        fn add(&self, what: What, cycles: u64) {
            add(&self.slots, number(what), cycles);
        }

        /// What was going on is over, and `next` begins.
        fn turn(&self, next: What) {
            let now = x86::rdtsc();
            let before = self.now.replace(Now {
                what: next,
                since: now,
                parts: 0,
            });
            if before.since != 0 {
                let whole = now - before.since;
                self.add(before.what, whole - before.parts);
                if before.parts != 0 {
                    add(&self.whole, number(before.what), whole);
                }
            }
            let due = NEXT.load(Relaxed);
            if now >= due && !ASKED.load(Relaxed) {
                let next = now + SECONDS * start::boot().tsc_hz;
                if NEXT.compare_exchange(due, next, Relaxed, Relaxed).is_ok() && due != 0 {
                    tell();
                }
            }
        }
    }

    pub(crate) fn enter() {
        // `left` says which level's.
        mine().turn(What::Units(false));
    }

    pub(crate) fn left(el1: bool, left: &Left) {
        about(What::Units(el1));
        mine().turn(match left {
            Left::Stub(Stub::Lookup) => What::Lookup,
            Left::Stub(Stub::Link) => What::Link,
            Left::Stub(Stub::Mem(_)) => What::Memory,
            Left::Stub(_) => What::Operate,
            Left::Fault(_) => What::Filled,
            Left::Float => What::FloatFault,
            Left::Interrupted => What::Interrupted,
        });
    }

    /// The same where code goes on without an end of [`Host::enter`].
    pub(crate) fn short(el1: bool, what: What) {
        about(What::Units(el1));
        mine().turn(what);
    }

    /// What is going on is this.
    pub(crate) fn about(what: What) {
        let now = &mine().now;
        now.set(Now { what, ..now.get() });
    }

    /// Runs a part of what is going on, whose time is not to count as that.
    pub(crate) fn part<T>(what: What, run: impl FnOnce() -> T) -> T {
        let from = x86::rdtsc();
        let result = run();
        let cycles = x86::rdtsc() - from;
        let mine = mine();
        mine.add(what, cycles);
        let now = mine.now.get();
        mine.now.set(Now {
            parts: now.parts + cycles,
            ..now
        });
        result
    }

    /// Whether the instruction `word`, which the ARM system does not know, was a program's wish for this.
    pub(crate) fn asked(word: u32) -> bool {
        const HLT: u32 = 0xd440_0000;
        match word {
            _ if word == HLT | 0x7a11 << 5 => {}
            _ if word == HLT | 0x7a12 << 5 => tell(),
            _ => return false,
        }
        ASKED.store(true, Relaxed);
        // Another vCPU may be adding to its own meanwhile, and then keeps a count that was to go.
        for table in &TABLES {
            let of_reasons = table.slots.iter().chain(&table.whole);
            for slot in of_reasons.chain(&table.words) {
                slot.1.store(0, Relaxed);
                slot.2.store(0, Relaxed);
            }
        }
        true
    }

    /// Over all vCPUs, what took the most time first.
    fn summed(slots: impl Iterator<Item = &'static Slot>) -> Vec<(u64, (u64, u64))> {
        let mut all = BTreeMap::new();
        for slot in slots {
            let [number, times, cycles] = [&slot.0, &slot.1, &slot.2].map(|n| n.load(Relaxed));
            if times != 0 {
                let sum = all.entry(number).or_insert((0, 0));
                *sum = (sum.0 + times, sum.1 + cycles);
            }
        }
        let mut all: Vec<_> = all.into_iter().collect();
        all.sort_by_key(|&(_, (_, cycles))| core::cmp::Reverse(cycles));
        all
    }

    /// Writes all counts to the log.
    pub(crate) fn tell() {
        let all = summed(TABLES.iter().flat_map(|table| &table.slots));
        let total: u64 = all.iter().map(|&(_, (_, cycles))| cycles).sum();
        let mhz = start::boot().tsc_hz / 1_000_000;
        log::log!(
            "counts: {} ms on all vCPUs together, {} MiB of heap left",
            total / mhz.max(1) / 1000,
            heap::left() >> 8
        );
        for (number, (times, cycles)) in all {
            log::log!(
                "counts: {:6.2} % {times:>10} times {:>8} ns  {}",
                cycles as f64 * 100.0 / total as f64,
                cycles * 1000 / times / mhz.max(1),
                name(number)
            );
        }
        // The lines above are without their parts, which have lines of their own, one for all that they were parts of.
        let whole = summed(TABLES.iter().flat_map(|table| &table.whole));
        for (number, (times, cycles)) in whole.into_iter().take(TOLD) {
            log::log!(
                "counts: with its parts {:6.2} % {times:>10} times {:>8} ns  {}",
                cycles as f64 * 100.0 / total as f64,
                cycles * 1000 / times / mhz.max(1),
                name(number)
            );
        }
        log::log!("counts: units {:?}", host::kept().tally());
        log::log!("counts: cache {:?}", host::cache_tally());
        // These are parts of the above, and of what is their own time: walks and pages found on the way too.
        let words = summed(TABLES.iter().flat_map(|table| &table.words));
        for (word, (times, cycles)) in words.into_iter().take(TOLD) {
            log::log!(
                "counts: of it {:6.2} % {times:>10} times {:>8} ns  {word:08x} {:?}",
                cycles as f64 * 100.0 / total as f64,
                cycles * 1000 / times / mhz.max(1),
                a64::decode(word as u32)
            );
        }
    }

    /// Runs what Rust does for the instruction `word`.
    fn for_word<T>(word: u32, run: impl FnOnce() -> T) -> T {
        let from = x86::rdtsc();
        let result = run();
        add(&mine().words, word.into(), x86::rdtsc() - from);
        result
    }

    /// A translator whose time counts as [`What::Translate`].
    pub(crate) struct Timed<'a, T>(pub(crate) &'a mut T);

    impl<T: Translate> Translate for Timed<'_, T> {
        fn translate(
            &mut self,
            words: &[u32],
            entry: u32,
            ctx: Ctx,
            tagged: &[u16],
            peek: &mut Peek<'_>,
            out: &mut Unit,
        ) -> bool {
            part(What::Translate, || {
                self.0.translate(words, entry, ctx, tagged, peek, out)
            })
        }

        fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
            for_word(word, || self.0.operate(number, cpu, word));
        }

        fn access(
            &mut self,
            number: u16,
            vcpu: &mut Vcpu,
            word: u32,
            host: &mut dyn Host,
        ) -> Result<(), Undone> {
            for_word(word, || self.0.access(number, vcpu, word, host))
        }

        fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
            self.0.reach(vcpu, word)
        }
    }
}
