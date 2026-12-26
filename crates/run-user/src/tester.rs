//! A translator in the instruction tests: it runs their words on this host's CPU.

use a64_tests::{Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};
use cache::Cache;
use runtime::{
    Access, CodePage, Exception, Fault, Frame, Host, Left, Next, PAGE_WORDS, Runtime, Stopped,
    SysReg, Translate,
};
use state::{Features, Flags, Plan, Vcpu, to_arm};
use unit::{FlagsAt, SpaceId};

use crate::{Code, Error, Region, Thread};

/// Bytes for the units of one run, which need far less.
const CODE: usize = 1 << 20;
const TABLES: usize = 1 << 16;
const TABLE_ENTRIES: u32 = 1 << 10;
/// There is one address space, and no address in it that the case does not name.
const SPACE: SpaceId = SpaceId(0);
const PAGE: u64 = PAGE_WORDS as u64 * 4;

/// Runs instruction cases through a translator. A process has room for one at a time, as the window
/// has a fixed address.
pub struct Tester<T> {
    translator: T,
    plan: Plan,
    code: Code,
    cache: Cache,
    thread: Thread,
    vcpu: Box<Vcpu>,
    window: Region,
    /// What the units in the cache were made from: the address, and the words.
    made_from: (u64, Vec<u32>),
}

/// One run: the machine that has these words and this window, and nothing else.
struct Case<'a> {
    thread: &'a mut Thread,
    window: &'a mut Region,
    at: u64,
    words: &'a [u32],
    outcome: Outcome,
}

impl<T: Translate> Tester<T> {
    /// `plan` is the one `translator` keeps to, with 16 vector registers: a [`Thread`] moves no more.
    ///
    /// # Errors
    /// [`Error::Taken`] if there is another one in this process, or what the system says.
    pub fn new(translator: T, plan: Plan) -> Result<Tester<T>, Error> {
        assert!(
            !plan.features.has(Features::AVX512),
            "a plan with 32 vector registers"
        );
        let window = Region::new(WINDOW_AT, WINDOW_BYTES)?;
        let (code, [user, kernel]) = Code::new(CODE, TABLES)?;
        Ok(Tester {
            translator,
            plan,
            code,
            cache: Cache::new(user, kernel, 1, TABLE_ENTRIES),
            thread: Thread::new(code)?,
            vcpu: Box::new(Vcpu::RESET),
            window,
            made_from: (0, Vec::new()),
        })
    }
}

impl<T: Translate> Machine for Tester<T> {
    fn run(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>) -> Outcome {
        if (self.made_from.0, &*self.made_from.1) != (state.pc, words) {
            self.cache.drop_mapping(None, 0..=u64::MAX);
            self.made_from = (state.pc, words.to_vec());
        }
        let copied = self.window.write(memory.at, memory.bytes);
        assert_eq!(copied, Ok(()), "the window is not where every case has it");
        load(&mut self.vcpu, state);
        let mut case = Case {
            thread: &mut self.thread,
            window: &mut self.window,
            at: state.pc,
            words,
            outcome: Outcome::Done,
        };
        let mut runtime = Runtime::new(&self.cache, &self.code, &self.plan, 0);
        let stopped = runtime.run(&mut self.vcpu, &mut case, &mut self.translator);
        assert_eq!(stopped, Stopped::Left, "the translator's units don't run");
        let outcome = case.outcome;
        store(&self.vcpu, state);
        let copied = self.window.read(memory.at, memory.bytes);
        assert_eq!(copied, Ok(()), "the window went away");
        outcome
    }
}

fn load(vcpu: &mut Vcpu, state: &State) {
    *vcpu = Vcpu::RESET;
    let cpu = &mut vcpu.cpu;
    (cpu.x, cpu.sp, cpu.pc) = (state.x, state.sp, state.pc);
    cpu.v = state.v.map(|v| [v as u64, (v >> 64) as u64]);
    cpu.flags = Flags::from_arm(state.nzcv);
    cpu.fpcr = state.fpcr;
    cpu.set_fpsr(state.fpsr);
}

fn store(vcpu: &Vcpu, state: &mut State) {
    let cpu = &vcpu.cpu;
    *state = State {
        x: cpu.x,
        sp: cpu.sp,
        pc: cpu.pc,
        nzcv: to_arm(FlagsAt::Saved, cpu.flags, 0),
        v: cpu
            .v
            .map(|[low, high]| u128::from(high) << 64 | u128::from(low)),
        fpcr: cpu.fpcr,
        fpsr: cpu.fpsr(),
    };
}

/// ESR for an exception of this class, by a 32-bit instruction.
const fn syndrome(class: u32, immediate: u16) -> Outcome {
    Outcome::Exception(class << 26 | 1 << 25 | immediate as u32)
}
/// ESR for an access that ARM wants aligned, from the level it faulted at: its class, and in WnR and
/// DFSC what it was. What else ESR says of an access is left 0, as for every other host.
const fn unaligned(access: Access) -> u32 {
    0x24 << 26 | 1 << 25 | (access.write as u32) << 6 | 0x21
}
const SVC: u32 = 0x15;
const BRK: u32 = 0x3c;

impl Case<'_> {
    /// Whether the instruction at `pc` is one of the words.
    fn has(&self, pc: u64) -> bool {
        let offset = pc.wrapping_sub(self.at);
        offset.is_multiple_of(4) && offset / 4 < self.words.len() as u64
    }

    fn end(&mut self, outcome: Outcome) -> Next {
        self.outcome = outcome;
        Next::Leave
    }
}

impl Host for Case<'_> {
    unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left {
        // SAFETY: the caller's word. That a unit reaches nothing but the window is the translator's.
        unsafe { self.thread.enter(vcpu, frame) }
    }

    fn empty_returns(&self, _: bool) -> u64 {
        self.thread.empty_returns()
    }

    fn space(&self, _: &Vcpu) -> SpaceId {
        SPACE
    }

    /// What is on the page beside the words is 0, which is undefined.
    fn code_page(
        &mut self,
        _: &Vcpu,
        va: u64,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<CodePage, Fault> {
        if !self.has(va) {
            return Err(Fault(0));
        }
        let page = va & !(PAGE - 1);
        for (word, pc) in to.iter_mut().zip((page..).step_by(4)) {
            let index = pc.wrapping_sub(self.at) / 4;
            *word = if self.has(pc) {
                self.words[index as usize]
            } else {
                0
            };
        }
        Ok(CodePage {
            words: PAGE_WORDS,
            frame: page,
            space: SPACE,
        })
    }

    fn exception(&mut self, vcpu: &mut Vcpu, exception: Exception) -> Next {
        let outcome = match exception {
            _ if !self.has(vcpu.cpu.pc) => Outcome::Done,
            Exception::Svc(immediate) => syndrome(SVC, immediate),
            Exception::Brk(immediate) => syndrome(BRK, immediate),
            Exception::Unaligned(access) => Outcome::Exception(unaligned(access)),
            // The last two can't be: `has` answered for them.
            Exception::Undefined(_)
            | Exception::Hvc(_)
            | Exception::Eret
            | Exception::Fetch(_)
            | Exception::Misaligned => Outcome::Undefined,
        };
        self.end(outcome)
    }

    fn data_fault(&mut self, _: &mut Vcpu, va: u64, write: bool) -> Next {
        self.end(Outcome::Fault { va, write })
    }

    fn sys_read(&mut self, _: &mut Vcpu, _: SysReg) -> Option<u64> {
        None
    }

    fn sys_write(&mut self, _: &mut Vcpu, _: SysReg, _: u64) -> Option<Next> {
        None
    }

    fn maintain(&mut self, _: &mut Vcpu, word: u32, _: u64) -> Next {
        // Only those with op1 = 3 are for EL0.
        if word >> 16 & 7 == 3 {
            Next::Resume
        } else {
            self.end(Outcome::Undefined)
        }
    }

    fn synchronize(&mut self, _: &mut Vcpu, _: u32) -> Next {
        Next::Resume
    }

    fn wait(&mut self, _: &mut Vcpu, _: u32) -> Next {
        Next::Resume
    }

    fn interrupted(&mut self, _: &mut Vcpu) -> Next {
        Next::Resume
    }

    fn read(&mut self, _: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        self.window.read(va, to)
    }

    fn write(&mut self, _: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        self.window.write(va, from)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use a64_tests::CODE_AT;
    use runtime::Reach;
    use state::Cpu;
    use unit::{Ctx, EntryPoint, Exit, Home, JMP, MapId, Reloc, Row, Stub, Unit};

    use super::*;

    /// `add xD, xN, #immediate`
    const fn add(d: u32, n: u32, immediate: u32) -> u32 {
        0x9100_0000 | immediate << 10 | n << 5 | d
    }
    /// `ldr xT, [xN]`
    const fn ldr(t: u32, n: u32) -> u32 {
        0xf940_0000 | n << 5 | t
    }
    /// `str xT, [xN]`
    const fn str(t: u32, n: u32) -> u32 {
        0xf900_0000 | n << 5 | t
    }
    /// `ldrh wT, [xN]`, which this translator leaves to `Stub::Mem`.
    const fn ldrh(t: u32, n: u32) -> u32 {
        0x7940_0000 | n << 5 | t
    }
    /// `subs xD, xN, #0`, which it leaves to `Stub::Op`.
    const fn subs(d: u32, n: u32) -> u32 {
        0xf100_0000 | n << 5 | d
    }
    /// `b`, by so many words.
    const fn b(words: i32) -> u32 {
        0x1400_0000 | words as u32 & 0x03ff_ffff
    }

    /// Knows the instructions above, SVC, HVC and BRK, on registers the plan has in the host's.
    struct Small(Plan);

    impl Small {
        fn home(&self, register: u32) -> u8 {
            match self.0.map.x[(register & 31) as usize] {
                // The others need more than ModRM.
                Home::Reg(home) if home & 7 != 4 => home,
                home => panic!("X{} is in {home:?}", register & 31),
            }
        }

        /// `opcode`, with `register` and what `[base]` or, with `memory` false, `base` holds.
        fn operation(memory: bool, opcode: u8, register: u8, base: u8) -> Vec<u8> {
            let rex = 0x48 | register >> 3 << 2 | base >> 3;
            let operands = (register & 7) << 3 | base & 7;
            if memory {
                vec![rex, opcode, 0x40 | operands, 0]
            } else {
                vec![rex, opcode, 0xc0 | operands]
            }
        }
    }

    impl Translate for Small {
        fn translate(&mut self, words: &[u32], _: u64, entry: u32, _: Ctx, out: &mut Unit) -> bool {
            out.entries.push(EntryPoint {
                word: entry,
                host: 0,
            });
            let mut at = entry;
            let mut to = None;
            while to.is_none() && at < words.len() as u32 {
                let word = words[at as usize];
                let host = out.code.len() as u32;
                let mut stub = None;
                match word {
                    _ if word >> 22 == 0x244 => {
                        let (d, n) = (self.home(word), self.home(word >> 5));
                        // mov eax, immediate; lea d, [n + rax]
                        out.code.push(0xb8);
                        out.code.extend((word >> 10 & 0xfff).to_le_bytes());
                        let rex = 0x48 | d >> 3 << 2 | n >> 3;
                        out.code.extend([rex, 0x8d, 0x44 | (d & 7) << 3, n & 7, 0]);
                    }
                    _ if word >> 22 == 0x3e5 => {
                        let (t, n) = (self.home(word), self.home(word >> 5));
                        out.code.extend(Small::operation(true, 0x8b, t, n));
                    }
                    _ if word >> 22 == 0x3e4 => {
                        let (t, n) = (self.home(word), self.home(word >> 5));
                        out.code.extend(Small::operation(true, 0x89, t, n));
                    }
                    _ if word >> 22 == 0x1e5 => stub = Some(Stub::Mem(2)),
                    _ if word >> 22 == 0x3c4 => stub = Some(Stub::Op(1)),
                    _ if word >> 26 == 5 => {
                        to = Some(at as i32 + ((word << 6).cast_signed() >> 6));
                    }
                    _ => {
                        stub = Some(match word & 0xffe0_001f {
                            0xd400_0001 => Stub::Svc,
                            0xd400_0002 => Stub::Hvc,
                            0xd420_0000 => Stub::Brk,
                            _ => Stub::Undefined,
                        });
                        to = Some(at as i32 + 1);
                    }
                }
                let commit = out.code.len() as u32 - host;
                if let Some(id) = stub {
                    out.code.push(0xe8);
                    out.relocs.push(Reloc::Stub {
                        at: out.code.len() as u32,
                        id,
                    });
                    out.code.extend([0; 4]);
                }
                out.code.push(0x90);
                out.side.push(Row {
                    host,
                    word: at,
                    len: 1,
                    flags: FlagsAt::Saved,
                    map: MapId::PLAN,
                    commit: commit as u16,
                });
                at += 1;
            }
            while out.code.len() % 4 != 3 {
                out.code.push(0x90);
            }
            out.exits.push(Exit {
                host: out.code.len() as u32,
                target: i64::from(to.unwrap_or(at as i32)) * 4,
            });
            out.code.extend([JMP, 0, 0, 0, 0]);
            out.used = std::iter::once(entry..at).collect();
            true
        }

        fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
            assert_eq!(number, 1);
            let value = cpu.x[(word >> 5 & 31) as usize];
            cpu.x[(word & 31) as usize] = value;
            let sign = u32::from(value >> 63 != 0);
            let zero = u32::from(value == 0);
            cpu.flags = Flags::from_arm(sign << 31 | zero << 30 | 1 << 29);
        }

        fn access(
            &mut self,
            number: u16,
            vcpu: &mut Vcpu,
            word: u32,
            host: &mut dyn Host,
        ) -> Result<(), (u64, bool)> {
            assert_eq!(number, 2);
            let mut value = [0; 2];
            let va = vcpu.cpu.x[(word >> 5 & 31) as usize];
            host.read(vcpu, va, &mut value).map_err(|va| (va, false))?;
            vcpu.cpu.x[(word & 31) as usize] = u16::from_le_bytes(value).into();
            Ok(())
        }

        fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
            let load = word >> 22 == 0x3e5;
            (load || word >> 22 == 0x3e4).then_some(Reach {
                va: vcpu.cpu.x[(word >> 5 & 31) as usize],
                bytes: 8,
                write: !load,
            })
        }
    }

    struct Bench {
        tester: Tester<Small>,
        state: State,
        window: Box<[u8; WINDOW_BYTES]>,
        /// Tests may share a process, which has one window.
        _alone: MutexGuard<'static, ()>,
    }

    impl Bench {
        /// Every register has a value of its own.
        fn new() -> Bench {
            static ALONE: Mutex<()> = Mutex::new(());
            let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
            let plan = Plan::new(Features::default());
            let count = |at: usize| 0x0101_0101_0101_0101 * (at as u64 + 1);
            Bench {
                tester: Tester::new(Small(plan.clone()), plan).unwrap(),
                state: State {
                    x: std::array::from_fn(count),
                    sp: 0x7000,
                    pc: CODE_AT,
                    nzcv: 0b1010 << 28,
                    v: std::array::from_fn(|at| u128::from(count(at)) << 64 | at as u128),
                    fpcr: 0b11 << 22,
                    fpsr: 1 << 27 | 1 << 4,
                },
                window: Box::new(std::array::from_fn(|at| at as u8)),
                _alone: alone,
            }
        }

        fn run(&mut self, words: &[u32]) -> Outcome {
            let mut memory = Window {
                at: WINDOW_AT,
                bytes: &mut self.window,
            };
            self.tester.run(words, &mut self.state, &mut memory)
        }
    }

    #[test]
    fn an_instruction_changes_its_register_and_the_pc_and_nothing_else() {
        let mut bench = Bench::new();
        let mut expected = bench.state;
        for _ in 0..3 {
            assert_eq!(bench.run(&[add(8, 1, 5)]), Outcome::Done);
            expected.x[8] = expected.x[1] + 5;
            expected.pc += 4;
            assert_eq!(bench.state, expected);
        }
    }

    #[test]
    fn other_words_at_the_same_address_are_other_instructions() {
        let mut bench = Bench::new();
        for immediate in 0..50 {
            (bench.state.x[0], bench.state.pc) = (0, CODE_AT);
            assert_eq!(bench.run(&[add(0, 0, immediate)]), Outcome::Done);
            assert_eq!(bench.state.x[0], u64::from(immediate));
        }
    }

    #[test]
    fn loads_and_stores_reach_the_window() {
        let mut bench = Bench::new();
        bench.state.x[1] = WINDOW_AT + 8;
        let words = [ldr(0, 1), add(1, 1, 3), str(0, 1), ldrh(9, 1)];
        assert_eq!(bench.run(&words), Outcome::Done);
        assert_eq!(
            bench.window[..20],
            [
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 8, 9, 10, 11, 12, 13, 14, 15, 19
            ]
        );
        assert_eq!(bench.state.x[9], 0x0908);
        assert_eq!(bench.state.pc, CODE_AT + 16);
    }

    #[test]
    fn an_access_outside_the_window_leaves_the_state_from_before_it() {
        let end = WINDOW_AT + WINDOW_BYTES as u64;
        let mut bench = Bench::new();
        // The last two are addresses for which x86 tells none.
        for (at, va) in [
            (end - 1, end),
            (end, end),
            (WINDOW_AT - 1, WINDOW_AT - 1),
            (1 << 63 | 5, 1 << 63 | 5),
            ((1 << 47) - 7, (1 << 47) - 7),
        ] {
            for (word, write) in [(ldr(0, 1), false), (str(0, 1), true), (ldrh(0, 1), false)] {
                (bench.state.x[1], bench.state.pc) = (at, CODE_AT);
                let mut expected = bench.state;
                let outcome = bench.run(&[add(2, 2, 1), word, add(2, 2, 1)]);
                assert_eq!(outcome, Outcome::Fault { va, write }, "{word:x} at {at:x}");
                expected.x[2] += 1;
                expected.pc += 4;
                assert_eq!(bench.state, expected);
            }
        }
    }

    #[test]
    fn a_rare_operation_works_on_the_registers_and_flags() {
        let mut bench = Bench::new();
        for (value, nzcv) in [
            (0, 0b0110 << 28),
            (1 << 63, 0b1010 << 28),
            (1, 0b0010 << 28),
        ] {
            (bench.state.x[1], bench.state.pc) = (value, CODE_AT);
            assert_eq!(bench.run(&[subs(0, 1), add(0, 0, 1)]), Outcome::Done);
            assert_eq!((bench.state.x[0], bench.state.nzcv), (value + 1, nzcv));
        }
    }

    #[test]
    fn only_an_undefined_word_of_the_case_is_undefined() {
        let mut bench = Bench::new();
        assert_eq!(bench.run(&[add(0, 0, 1), 0]), Outcome::Undefined);
        assert_eq!(bench.state.pc, CODE_AT + 4);
        bench.state.pc = CODE_AT;
        assert_eq!(bench.run(&[add(0, 0, 1)]), Outcome::Done);
        assert_eq!(bench.state.pc, CODE_AT + 4);
    }

    #[test]
    fn what_asks_the_level_above_ends_with_arms_syndrome() {
        let mut bench = Bench::new();
        for (word, outcome) in [
            (0xd400_0001 | 0x1234 << 5, Outcome::Exception(0x5600_1234)),
            (0xd420_0000 | 7 << 5, Outcome::Exception(0xf200_0007)),
            // There is nobody to ask at EL0.
            (0xd400_0002, Outcome::Undefined),
        ] {
            bench.state.pc = CODE_AT;
            let mut expected = bench.state;
            assert_eq!(bench.run(&[b(1), word]), outcome);
            expected.pc += 4;
            assert_eq!(bench.state, expected);
        }
    }

    #[test]
    fn a_branch_out_of_the_words_ends_the_run_where_it_goes() {
        let mut bench = Bench::new();
        for words in [-5000_i64, -1, 2, 7, 5000] {
            bench.state.pc = CODE_AT;
            assert_eq!(bench.run(&[b(1), b(words as i32 - 1)]), Outcome::Done);
            assert_eq!(bench.state.pc, CODE_AT.wrapping_add_signed(words * 4));
        }
    }

    #[test]
    fn words_may_stand_across_two_pages() {
        let mut bench = Bench::new();
        (bench.state.x[0], bench.state.pc) = (0, CODE_AT + PAGE - 8);
        assert_eq!(bench.run(&[add(0, 0, 1); 5]), Outcome::Done);
        assert_eq!((bench.state.x[0], bench.state.pc), (5, CODE_AT + PAGE + 12));
    }

    #[test]
    fn a_process_has_one_window() {
        let bench = Bench::new();
        let plan = Plan::new(Features::default());
        let second = Tester::new(Small(plan.clone()), plan);
        assert!(matches!(second, Err(Error::Taken(_))));
        drop(bench);
    }
}
