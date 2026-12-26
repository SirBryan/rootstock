//! Several vCPUs on the same memory, and one that is interrupted at every host instruction.
//!
//! X0 points to memory, and X1 is how many rounds each vCPU does. A program that finds something wrong
//! ends before X1 is 0.
#![cfg(target_arch = "x86_64")]

use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::thread;

use cache::Cache;
use run_user::{Code, Thread};
use runtime::{
    AfterFault, CodePage, Exception, Fault, Frame, Host, Left, Memory, Next, PAGE_WORDS, Runtime,
    Stopped, SysReg, Undone,
};
use state::{Cpu, Features, Plan, Vcpu, to_arm};
use unit::{FlagsAt, SpaceId};
use xlate::Translator;

/// Adds one, in several sizes: twice at X0, then two bytes at X0 + 16, then 8 bytes at X0 + 24.
const ADD: &[u32] = &[
    0x5280_0022, // mov w2, #1
    0xf822_0003, // ldadd x2, x3, [x0]
    0xb8e2_0004, // ldaddal w2, w4, [x0]
    0x9100_4009, // add x9, x0, #16
    0x7822_0125, // ldaddh w2, w5, [x9]
    0x9100_6009, // add x9, x0, #24
    0xf822_013f, // stadd x2, [x9]
    0xf100_0421, // subs x1, x1, #1
    0x54ff_ff01, // b.ne -8
];

/// Counts at X0 + 64 with a plain load and store, under a lock at X0 of SWPA and STLR.
const LOCK: &[u32] = &[
    0x5280_0022, // mov w2, #1
    0xb8a2_8003, // swpa w2, w3, [x0]
    0x35ff_ffe3, // cbnz w3, -1
    0xf940_2004, // ldr x4, [x0, #64]
    0x9100_0484, // add x4, x4, #1
    0xf900_2004, // str x4, [x0, #64]
    0x889f_fc1f, // stlr wzr, [x0]
    0xf100_0421, // subs x1, x1, #1
    0x54ff_ff01, // b.ne -8
];

/// The same with CASA and LDCLRL, which must find the lock held.
const LOCK_CAS: &[u32] = &[
    0x2a1f_03e3, // mov w3, wzr
    0x5280_0022, // mov w2, #1
    0x88e3_7c02, // casa w3, w2, [x0]
    0x35ff_ffa3, // cbnz w3, -3
    0xf940_2004, // ldr x4, [x0, #64]
    0x9100_0484, // add x4, x4, #1
    0xf900_2004, // str x4, [x0, #64]
    0xb862_1005, // ldclrl w2, w5, [x0]
    0x3400_0065, // cbz w5, +3
    0xf100_0421, // subs x1, x1, #1
    0x54ff_fec1, // b.ne -10
];

/// Takes a node off a stack and puts it back. X0 points to the first node's address, and a count that
/// changes with every step. A node has the next one's address, and a word that says somebody has it.
const STACK: &[u32] = &[
    0xa940_0c02, // ldp x2, x3, [x0]
    0xb4ff_ffe2, // cbz x2, -1
    0xaa02_03e6, // mov x6, x2
    0xaa03_03e7, // mov x7, x3
    0xf940_0044, // ldr x4, [x2]
    0x9100_0465, // add x5, x3, #1
    0x4862_fc04, // caspal x2, x3, x4, x5, [x0]
    0xeb06_005f, // cmp x2, x6
    0xfa47_0060, // ccmp x3, x7, #0, eq
    0x54ff_ff01, // b.ne -8
    0x5280_0028, // mov w8, #1
    0x9100_204b, // add x11, x2, #8
    0xf828_0169, // ldadd x8, x9, [x11]
    0xb500_0229, // cbnz x9, +17
    0xcb08_03e9, // neg x9, x8
    0xf829_0169, // ldadd x9, x9, [x11]
    0xaa02_03ea, // mov x10, x2
    0xa940_0c02, // ldp x2, x3, [x0]
    0xaa02_03e6, // mov x6, x2
    0xaa03_03e7, // mov x7, x3
    0xf900_0142, // str x2, [x10]
    0xaa0a_03e4, // mov x4, x10
    0x9100_0465, // add x5, x3, #1
    0x4862_fc04, // caspal x2, x3, x4, x5, [x0]
    0xeb06_005f, // cmp x2, x6
    0xfa47_0060, // ccmp x3, x7, #0, eq
    0x54ff_ff01, // b.ne -8
    0xf100_0421, // subs x1, x1, #1
    0x54ff_fc81, // b.ne -28
    0xaa1f_03e1, // mov x1, xzr
];

/// Stores a pair of equal numbers, X9 and up, and loads it: its halves may never differ, as long as it is
/// at a multiple of 16.
const PAIR_AT_16: &[u32] = &[
    0xa941_0c02, // ldp x2, x3, [x0, #16]
    0xeb03_005f, // cmp x2, x3
    0x5400_0141, // b.ne +10
    0x6d41_0400, // ldp d0, d1, [x0, #16]
    0x9e66_0004, // fmov x4, d0
    0x9e66_0025, // fmov x5, d1
    0xeb05_009f, // cmp x4, x5
    0x5400_00a1, // b.ne +5
    0x8b09_0028, // add x8, x1, x9
    0xa901_2008, // stp x8, x8, [x0, #16]
    0xf100_0421, // subs x1, x1, #1
    0x54ff_fea1, // b.ne -11
];

/// The same at another offset.
const PAIR_AT_8: &[u32] = &[
    0xa940_8c02, // ldp x2, x3, [x0, #8]
    0xeb03_005f, // cmp x2, x3
    0x5400_0141, // b.ne +10
    0x6d40_8400, // ldp d0, d1, [x0, #8]
    0x9e66_0004, // fmov x4, d0
    0x9e66_0025, // fmov x5, d1
    0xeb05_009f, // cmp x4, x5
    0x5400_00a1, // b.ne +5
    0x8b09_0028, // add x8, x1, x9
    0xa900_a008, // stp x8, x8, [x0, #8]
    0xf100_0421, // subs x1, x1, #1
    0x54ff_fea1, // b.ne -11
];

/// Sets and clears the bit in X2, which no other vCPU touches, and flips it twice. The greatest and the
/// least X1 go to X0 + 8 and X0 + 16.
const BITS: &[u32] = &[
    0xf822_3004, // ldset x2, x4, [x0]
    0xea02_009f, // tst x4, x2
    0x5400_0181, // b.ne +12
    0xf8e2_1004, // ldclral x2, x4, [x0]
    0xea02_009f, // tst x4, x2
    0x5400_0120, // b.eq +9
    0x3822_2004, // ldeorb w2, w4, [x0]
    0x3822_2004, // ldeorb w2, w4, [x0]
    0x9100_2009, // add x9, x0, #8
    0xf8e1_4124, // ldsmaxal x1, x4, [x9]
    0x9100_4009, // add x9, x0, #16
    0xf861_7124, // lduminl x1, x4, [x9]
    0xf100_0421, // subs x1, x1, #1
    0x54ff_fe61, // b.ne -13
];

/// Stores to X0, then loads from X2, where another vCPU does the reverse; what it found goes to X6 on.
/// The rounds start together, by the turns at X4 and X5.
const STORE_THEN_LOAD: &[u32] = &[
    0xaa1f_03e3, // mov x3, xzr
    0x9100_0463, // add x3, x3, #1
    0xc89f_fc83, // stlr x3, [x4]
    0xc8df_fca7, // ldar x7, [x5]
    0xeb03_00ff, // cmp x7, x3
    0x54ff_ffc3, // b.lo -2
    0xf900_0003, // str x3, [x0]
    0xd503_3bbf, // dmb ish
    0xf940_0048, // ldr x8, [x2]
    0xf800_84c8, // str x8, [x6], #8
    0xeb01_007f, // cmp x3, x1
    0x54ff_fec1, // b.ne -10
];

/// The same with STLR and LDAR, without a barrier.
const RELEASE_THEN_ACQUIRE: &[u32] = &[
    0xaa1f_03e3, // mov x3, xzr
    0x9100_0463, // add x3, x3, #1
    0xc89f_fc83, // stlr x3, [x4]
    0xc8df_fca7, // ldar x7, [x5]
    0xeb03_00ff, // cmp x7, x3
    0x54ff_ffc3, // b.lo -2
    0xc89f_fc03, // stlr x3, [x0]
    0xc8df_fc48, // ldar x8, [x2]
    0xf800_84c8, // str x8, [x6], #8
    0xeb01_007f, // cmp x3, x1
    0x54ff_fee1, // b.ne -9
];

/// Each form of an atomic, with addresses in registers of all kinds.
const ALL: &[u32] = &[
    0xf822_0003, // ldadd x2, x3, [x0]
    0x3822_0004, // ldaddb w2, w4, [x0]
    0xf825_001f, // stadd x5, [x0]
    0xf825_101f, // stclr x5, [x0]
    0xb822_301f, // stset w2, [x0]
    0xf825_1013, // ldclr x5, x19, [x0]
    0x7822_2008, // ldeorh w2, w8, [x0]
    0xf822_301f, // stset x2, [x0]
    0xf822_3014, // ldset x2, x20, [x0]
    0x3822_4015, // ldsmaxb w2, w21, [x0]
    0xf825_700a, // ldumin x5, x10, [x0]
    0xf825_8005, // swp x5, x5, [x0]
    0xc8a5_7c02, // cas x5, x2, [x0]
    0xc8a5_7c02, // cas x5, x2, [x0]
    0x48a3_7c02, // cash w3, w2, [x0]
    0xb100_04a6, // adds x6, x5, #1
    0x0824_7c02, // casp w4, w5, w2, w3, [x0]
    0x9a85_04c6, // csinc x6, x6, x5, eq
    0x4824_7c02, // casp x4, x5, x2, x3, [x0]
    0x4824_7ce0, // casp x4, x5, x0, x1, [x7]
    0x4820_7ce4, // casp x0, x1, x4, x5, [x7]
    0xaa0b_03e0, // mov x0, x11
    0xaa0c_03e1, // mov x1, x12
    0x4822_7ce0, // casp x2, x3, x0, x1, [x7]
    0x4822_7c24, // casp x2, x3, x4, x5, [x1]
];

/// Counts with exclusives: 8 bytes at X0, a byte at X0 + 16, and a pair at X0 + 32 whose halves must
/// never differ.
const EXCLUSIVE_COUNTERS: &[u32] = &[
    0xc85f_7c02, // ldxr x2, [x0]
    0x9100_0442, // add x2, x2, #1
    0xc803_7c02, // stxr w3, x2, [x0]
    0x35ff_ffa3, // cbnz w3, -3
    0x9100_4009, // add x9, x0, #16
    0x085f_fd22, // ldaxrb w2, [x9]
    0x1100_0442, // add w2, w2, #1
    0x0803_fd22, // stlxrb w3, w2, [x9]
    0x35ff_ffa3, // cbnz w3, -3
    0x9100_8009, // add x9, x0, #32
    0xc87f_9524, // ldaxp x4, x5, [x9]
    0xeb05_009f, // cmp x4, x5
    0x5400_00e1, // b.ne +7
    0x9100_0484, // add x4, x4, #1
    0x9100_04a5, // add x5, x5, #1
    0xc823_9524, // stlxp w3, x4, x5, [x9]
    0x35ff_ff43, // cbnz w3, -6
    0xf100_0421, // subs x1, x1, #1
    0x54ff_fdc1, // b.ne -18
];

/// Each form of an exclusive, with addresses in registers of all kinds; some of the stores must fail.
const EXCLUSIVES: &[u32] = &[
    0xc85f_7ce2, // ldxr x2, [x7]
    0xc803_7ce5, // stxr w3, x5, [x7]
    0xc804_7ce5, // stxr w4, x5, [x7]
    0x085f_7ce2, // ldxrb w2, [x7]
    0x0803_fce5, // stlxrb w3, w5, [x7]
    0xc87f_14e4, // ldxp x4, x5, [x7]
    0xc823_10e1, // stxp w3, x1, x4, [x7]
    0xc87f_a428, // ldaxp x8, x9, [x1]
    0xc82a_8420, // stlxp w10, x0, x1, [x1]
    0x887f_1424, // ldxp w4, w5, [x1]
    0x8823_1025, // stxp w3, w5, w4, [x1]
    0xc85f_7ce2, // ldxr x2, [x7]
    0xc803_7c25, // stxr w3, x5, [x1]
    0xc85f_7ce2, // ldxr x2, [x7]
    0xd503_3f5f, // clrex
    0xc823_14e4, // stxp w3, x4, x5, [x7]
];

const CODE_AT: u64 = 0x100_0000_0000;
const SPACE: SpaceId = SpaceId(0);

/// Memory of the vCPUs, on cache lines of its own. Its address here is the one there.
#[repr(align(128))]
struct Shared([AtomicU64; 64]);

impl Shared {
    fn new() -> Shared {
        Shared(std::array::from_fn(|_| AtomicU64::new(0)))
    }

    fn at(&self, index: usize) -> u64 {
        self.0[index].as_ptr() as u64
    }

    fn get(&self, index: usize) -> u64 {
        self.0[index].load(SeqCst)
    }

    fn all(&self) -> Vec<u64> {
        (0..64).map(|index| self.get(index)).collect()
    }
}

/// What the vCPUs have in common: they run the same units.
struct Machine {
    words: &'static [u32],
    code: Code,
    cache: Cache,
    plan: Plan,
}

/// One vCPU's host.
struct Vm<'a> {
    machine: &'a Machine,
    thread: Thread,
    /// Host instructions until an interrupt. Without it there is none, and nothing is stepped.
    interrupt_in: Option<u64>,
    interrupted: bool,
    /// What is to be true where the interrupt is taken.
    check: &'a dyn Fn(&Cpu),
}

#[expect(clippy::unwrap_used, reason = "a helper of the tests here")]
impl Machine {
    fn new(words: &'static [u32]) -> Machine {
        let (code, [user, kernel]) = Code::new(1 << 16, 1 << 16).unwrap();
        Machine {
            words,
            code,
            cache: Cache::new(user, kernel, VCPUS, 1 << 10),
            plan: Plan::new(Features::default()),
        }
    }

    /// Runs from the first word until it goes past the last. Whether an interrupt came is the answer.
    fn run(
        &self,
        number: usize,
        vcpu: &mut Vcpu,
        interrupt_in: Option<u64>,
        check: &dyn Fn(&Cpu),
    ) -> bool {
        vcpu.cpu.pc = CODE_AT;
        let mut vm = Vm {
            machine: self,
            thread: Thread::new(self.code, &self.plan).unwrap(),
            interrupt_in,
            interrupted: false,
            check,
        };
        let mut translator = Translator::new(self.plan.clone());
        let stopped = Runtime::new(&self.cache, &self.code, &self.plan, number).run(
            vcpu,
            &mut vm,
            &mut translator,
        );
        assert_eq!(stopped, Stopped::Left);
        assert_eq!(vcpu.cpu.pc, self.end(), "it stopped at a word");
        vm.interrupted
    }

    fn end(&self) -> u64 {
        CODE_AT + 4 * self.words.len() as u64
    }
}

impl Host for Vm<'_> {
    unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left {
        // SAFETY: the caller's word, here and below. The programs reach nothing but a `Shared`.
        let mut enter = |frame: &mut Frame| unsafe { self.thread.enter(vcpu, frame) };
        let asked = frame.eflags & Frame::TRAP != 0;
        while let Some(left) = self.interrupt_in {
            if left == 0 && !asked {
                self.interrupt_in = None;
                return Left::Interrupted;
            }
            self.interrupt_in = Some(left.saturating_sub(1));
            frame.eflags |= Frame::TRAP;
            let left = enter(frame);
            if left != Left::Interrupted || asked {
                return left;
            }
        }
        enter(frame)
    }

    fn empty_returns(&self, _: bool) -> u64 {
        self.thread.empty_returns()
    }

    fn space(&self, _: &Vcpu) -> SpaceId {
        SPACE
    }

    fn code_page(&mut self, _: &Vcpu, va: u64) -> Result<CodePage, Fault> {
        if va == self.machine.end() {
            return Err(Fault(0));
        }
        Ok(CodePage {
            words: PAGE_WORDS,
            frame: 0,
            space: SPACE,
        })
    }

    fn copy_code(
        &mut self,
        _: &Vcpu,
        _: &CodePage,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<(), Fault> {
        to.fill(0);
        to[..self.machine.words.len()].copy_from_slice(self.machine.words);
        Ok(())
    }

    fn exception(&mut self, _: &mut Vcpu, _: Exception) -> Next {
        Next::Leave
    }

    fn data_fault(&mut self, _: &mut Vcpu, _: u64, _: bool) -> AfterFault {
        Next::Leave.into()
    }

    fn sys_read(&mut self, _: &mut Vcpu, _: SysReg) -> Option<u64> {
        None
    }

    fn sys_write(&mut self, _: &mut Vcpu, _: SysReg, _: u64) -> Option<Next> {
        None
    }

    fn maintain(&mut self, _: &mut Vcpu, _: u32, _: u64) -> Next {
        Next::Leave
    }

    fn synchronize(&mut self, _: &mut Vcpu, _: u32) -> Next {
        Next::Leave
    }

    fn wait(&mut self, _: &mut Vcpu, _: u32) -> Next {
        Next::Leave
    }

    fn call_others(&mut self) {}

    fn interrupted(&mut self, vcpu: &mut Vcpu) -> Next {
        self.interrupted = true;
        (self.check)(&vcpu.cpu);
        Next::Resume
    }
}

impl Memory for Vm<'_> {
    fn read(&mut self, _: &Vcpu, va: u64, _: &mut [u8]) -> Result<(), u64> {
        Err(va)
    }

    fn write(&mut self, _: &Vcpu, va: u64, _: &[u8]) -> Result<(), u64> {
        Err(va)
    }

    fn exchange(&mut self, _: &Vcpu, _: u64, _: usize, _: u128, _: u128) -> Result<u128, Undone> {
        Err(Undone::Unknown)
    }
}

const VCPUS: usize = 4;

/// Runs a program on this many vCPUs at once. `registers` are X0 and on for each of them.
fn together<const N: usize>(
    words: &'static [u32],
    vcpus: usize,
    registers: impl Fn(u64) -> [u64; N],
) {
    let machine = Machine::new(words);
    thread::scope(|scope| {
        for number in 0..vcpus {
            let (machine, first) = (&machine, registers(number as u64));
            scope.spawn(move || {
                let mut vcpu = Box::new(Vcpu::RESET);
                vcpu.cpu.x[..N].copy_from_slice(&first);
                machine.run(number, &mut vcpu, None, &|_| ());
                assert_eq!(vcpu.cpu.x[1], 0, "vCPU {number} found something wrong");
            });
        }
    });
}

const ROUNDS: u64 = 50_000;
const TOTAL: u64 = ROUNDS * VCPUS as u64;

#[test]
fn no_addition_is_lost() {
    let memory = Shared::new();
    together(ADD, VCPUS, |_| [memory.at(0), ROUNDS]);
    assert_eq!(memory.all()[..4], [2 * TOTAL, 0, TOTAL % (1 << 16), TOTAL]);
}

#[test]
fn no_addition_with_exclusives_is_lost() {
    let memory = Shared::new();
    together(EXCLUSIVE_COUNTERS, VCPUS, |_| [memory.at(0), ROUNDS]);
    assert_eq!(memory.all()[..6], [TOTAL, 0, TOTAL % 256, 0, TOTAL, TOTAL]);
}

#[test]
fn a_lock_keeps_the_others_out() {
    for words in [LOCK, LOCK_CAS] {
        let memory = Shared::new();
        together(words, VCPUS, |_| [memory.at(0), ROUNDS]);
        assert_eq!((memory.get(0), memory.get(8)), (0, TOTAL));
    }
}

/// The offset or the base, or both, make the address a multiple of 16.
#[test]
fn nobody_sees_half_of_an_aligned_pair() {
    for (words, base) in [(PAIR_AT_16, 0), (PAIR_AT_8, 1)] {
        let memory = Shared::new();
        together(words, VCPUS, |number| {
            let mut registers = [0; 10];
            (registers[0], registers[1]) = (memory.at(base), 100 * ROUNDS);
            registers[9] = number << 32;
            registers
        });
        assert_eq!(memory.get(2), memory.get(3));
    }
}

#[test]
fn a_node_is_taken_by_one_vcpu_alone() {
    const NODES: usize = 6;
    let memory = Shared::new();
    let node = |index: usize| memory.at(8 * (index + 1));
    for index in 0..NODES {
        let next = if index + 1 < NODES {
            node(index + 1)
        } else {
            0
        };
        memory.0[8 * (index + 1)].store(next, SeqCst);
    }
    memory.0[0].store(node(0), SeqCst);
    together(STACK, VCPUS, |_| [memory.at(0), ROUNDS]);
    assert_eq!(memory.get(1), 2 * TOTAL);
    let mut left: Vec<u64> = (0..NODES).map(node).collect();
    let mut at = memory.get(0);
    while at != 0 {
        let place = left.iter().position(|&node| node == at);
        left.remove(place.unwrap());
        // SAFETY: one of the nodes, by the line above.
        at = unsafe { AtomicU64::from_ptr(at as *mut u64) }.load(SeqCst);
    }
    assert!(left.is_empty(), "lost: {left:x?}");
}

#[test]
fn bits_and_bounds_of_several_vcpus_dont_disturb_each_other() {
    let memory = Shared::new();
    memory.0[2].store(u64::MAX, SeqCst);
    together(BITS, VCPUS, |number| [memory.at(0), ROUNDS, 1 << number]);
    assert_eq!(memory.all()[..3], [0, ROUNDS, 1]);
}

/// ARM forbids that both of two vCPUs store, and then load the value from before the other's store. An
/// x86 CPU does it all the time where nothing keeps it from it.
#[test]
fn a_store_is_seen_before_a_later_load() {
    for words in [STORE_THEN_LOAD, RELEASE_THEN_ACQUIRE] {
        let memory = Shared::new();
        let found: [Vec<AtomicU64>; 2] =
            [(); 2].map(|()| (0..ROUNDS).map(|_| AtomicU64::new(0)).collect());
        let machine = Machine::new(words);
        thread::scope(|scope| {
            for (number, found) in found.iter().enumerate() {
                let (machine, memory) = (&machine, &memory);
                scope.spawn(move || {
                    let mut vcpu = Box::new(Vcpu::RESET);
                    let cell = |vcpu: usize| memory.at(16 * vcpu);
                    let turn = |vcpu: usize| memory.at(32 + 16 * vcpu);
                    let other = 1 - number;
                    vcpu.cpu.x[..3].copy_from_slice(&[cell(number), ROUNDS, cell(other)]);
                    let results = found[0].as_ptr() as u64;
                    vcpu.cpu.x[4..7].copy_from_slice(&[turn(number), turn(other), results]);
                    machine.run(number, &mut vcpu, None, &|_| ());
                });
            }
        });
        let [a, b] = &found;
        for (round, (a, b)) in (1..).zip(a.iter().zip(b)) {
            let (a, b) = (a.load(SeqCst), b.load(SeqCst));
            assert!(a >= round || b >= round, "round {round}: found {a} and {b}");
        }
    }
}

/// What a program without a branch leaves, all of it.
#[derive(Debug, PartialEq)]
struct After {
    x: [u64; 31],
    sp: u64,
    monitor: (u64, [u64; 2]),
    memory: Vec<u64>,
}

impl After {
    fn new(cpu: &Cpu, memory: &Shared) -> After {
        After {
            x: cpu.x,
            sp: cpu.sp,
            monitor: (cpu.excl_addr, cpu.excl_val),
            memory: memory.all(),
        }
    }
}

/// Runs a program without a branch, and again for each of its host instructions, with an interrupt
/// before that one. Wherever it is taken, the state is the one between two of the program's words.
fn interrupt_everywhere(words: &'static [u32]) {
    let memory = Shared::new();
    let start = || {
        for (index, cell) in (0..).zip(&memory.0) {
            cell.store(0x8182_8384_8586_8788 + index * 0x0101_0101, SeqCst);
        }
        let mut vcpu = Box::new(Vcpu::RESET);
        vcpu.cpu.x = std::array::from_fn(|at| 0x0123_4567_89ab_cdef * (at as u64 + 1));
        (vcpu.cpu.x[0], vcpu.cpu.x[1]) = (memory.at(0), memory.at(16));
        (vcpu.cpu.x[7], vcpu.cpu.sp) = (memory.at(32), memory.at(48));
        (vcpu.cpu.x[11], vcpu.cpu.x[12]) = (memory.at(0), memory.at(16));
        vcpu
    };
    let expected: Vec<After> = (0..=words.len())
        .map(|count| {
            let mut vcpu = start();
            if count > 0 {
                Machine::new(&words[..count]).run(0, &mut vcpu, None, &|_| ());
            }
            After::new(&vcpu.cpu, &memory)
        })
        .collect();
    let machine = Machine::new(words);
    let mut vcpu = start();
    machine.run(0, &mut vcpu, None, &|_| ());
    let nzcv = |cpu: &Cpu| to_arm(FlagsAt::Saved, cpu.flags, 0);
    let flags = nzcv(&vcpu.cpu);
    let mut at = 0;
    loop {
        let mut vcpu = start();
        let check = |cpu: &Cpu| {
            let word = (cpu.pc - CODE_AT) as usize / 4;
            assert_eq!(
                After::new(cpu, &memory),
                expected[word],
                "before word {word}, at {at}"
            );
        };
        let interrupted = machine.run(0, &mut vcpu, Some(at), &check);
        assert_eq!(
            Some(&After::new(&vcpu.cpu, &memory)),
            expected.last(),
            "at {at}"
        );
        assert_eq!(nzcv(&vcpu.cpu), flags, "at {at}");
        if !interrupted {
            break;
        }
        at += 1;
    }
    assert!(at as usize > words.len(), "it was never interrupted");
}

#[test]
fn an_interrupt_finds_an_atomic_done_or_not_begun() {
    interrupt_everywhere(ALL);
}

#[test]
fn an_interrupt_finds_an_exclusive_done_or_not_begun() {
    interrupt_everywhere(EXCLUSIVES);
}
