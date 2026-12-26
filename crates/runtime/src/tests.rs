//! The loop on a pretend CPU: a few made-up ARM instructions, translated to made-up host code that a
//! few lines here run. A plain interpreter of the same program says what the registers must be, at
//! the end and wherever the host is asked in between.
extern crate std;

use alloc::vec;
use alloc::vec::Vec;
use core::ptr::NonNull;
use std::collections::BTreeSet;

use cache::{Area, Level};
use state::{Cpu, Features};
use unit::{EntryPoint, Exit, Home, MapId, Reloc, Row};

use super::*;

/// Where the program's page is.
const PAGE: u64 = 0x10000;
const FRAME: u64 = 5;

/// `op`, an operand and a register.
const fn word(op: u32, operand: u32, register: u32) -> u32 {
    op << 24 | operand << 5 | register
}
const ADD: u32 = 1;
/// To a word of the page.
const B: u32 = 2;
const SVC: u32 = 3;
/// From where X0 points.
const LOAD: u32 = 4;
/// `Stub::Op`: X3 += X0.
const OP: u32 = 5;
const MRS: u32 = 6;
/// To a word of the page, by its address.
const BR: u32 = 7;
const MSR: u32 = 8;
/// Counts the register down, and goes to a word of the page unless it is 0 now.
const LOOP: u32 = 9;
/// `Stub::Mem`: a load from where X0 points, into a register that is in memory.
const MEM: u32 = 10;
const TLBI: u32 = 11;
/// X3 += X0 again, by an instruction that the CPU does not do.
const FLOAT: u32 = 12;
/// The same, and in one row with the ADD behind it.
const FLOAT_ADD: u32 = 13;

/// The instruction after which FPCR is not 0 any more.
const FPCR_AT: u32 = 18;
const FPCR: u32 = SysReg::FPCR.0 as u32;
const FPSR: u32 = SysReg::FPSR.0 as u32;
/// X8 at the start. FPCR keeps the default NaN and the rounding, and FPSR keeps QC.
const X8: u64 = 1 << 27 | 1 << 25 | 1 << 22;

const PROGRAM: [u32; 26] = [
    word(ADD, 8, 0),
    word(ADD, 3, 1),
    word(LOAD, 0, 2),
    word(ADD, 8, 0),
    word(OP, 0, 0),
    word(MRS, 9, 2),
    word(MEM, 0, 4),
    word(TLBI, 0, 0),
    word(LOOP, 2, 1),
    word(SVC, 1, 0),
    word(FLOAT, 0, 0),
    word(FLOAT, 0, 0),
    word(FLOAT_ADD, 0, 0),
    word(ADD, 2, 1),
    word(MSR, 9, 0),
    word(BR, 17, 0),
    word(0, 0, 0),
    word(ADD, 1, 8),
    word(MSR, FPCR, 8),
    word(MRS, FPCR, 2),
    word(MSR, FPCR, 8),
    word(SVC, 1, 0),
    word(MSR, FPSR, 8),
    word(MRS, FPSR, 2),
    word(SVC, 1, 0),
    word(SVC, 2, 0),
];

fn memory(va: u64) -> u64 {
    va * 3
}

/// PC and the registers the program uses.
type Seen = (u64, [u64; 9]);

fn seen(cpu: &Cpu) -> Seen {
    let mut x = [0; 9];
    x.copy_from_slice(&cpu.x[..9]);
    (cpu.pc, x)
}

/// Every state the program goes through, before each instruction.
fn expected() -> Vec<Seen> {
    let (mut pc, mut x) = (0, [0u64; 9]);
    x[8] = X8;
    let mut states = Vec::new();
    loop {
        states.push((PAGE + pc as u64 * 4, x));
        let (op, operand) = (PROGRAM[pc] >> 24, u64::from(PROGRAM[pc] >> 5 & 0xffff));
        let register = (PROGRAM[pc] & 31) as usize;
        pc += 1;
        match op {
            ADD => x[register] += operand,
            LOAD | MEM => x[register] = memory(x[0]),
            OP | FLOAT | FLOAT_ADD => x[3] += x[0],
            MRS if PROGRAM[pc - 1] >> 5 & 0xffff == FPCR => x[register] = 1 << 25 | 1 << 22,
            MRS if PROGRAM[pc - 1] >> 5 & 0xffff == FPSR => x[register] = 1 << 27 | 1,
            MRS => x[register] = 700 + operand,
            LOOP => {
                x[register] -= 1;
                if x[register] != 0 {
                    pc = operand as usize;
                }
            }
            SVC if operand == 2 => return states,
            SVC => x[5] += 1,
            B | BR => pc = operand as usize,
            _ => {}
        }
    }
}

/// Every stub has an address behind the code.
struct Stubs(u64);

const STUBS: [Stub; 9] = [
    Stub::Lookup,
    Stub::Link,
    Stub::Svc,
    Stub::SysRead,
    Stub::SysWrite,
    Stub::Op(7),
    Stub::Mem(8),
    Stub::Tlbi,
    Stub::Undefined,
];

impl Addresses for Stubs {
    fn stub(&self, stub: Stub, _: Ctx) -> Option<u64> {
        STUBS
            .iter()
            .position(|&other| other == stub)
            .map(|at| self.0 + at as u64)
    }
    fn known(&self, _: u32, _: Ctx) -> Option<u64> {
        None
    }
}

/// Host code: `ADDI r, n`; `LOAD r, [s]`; `MOVE r, s`; `DEC r`, which sets ZF; `JNZ` over some bytes;
/// and x86's own `call`, `jmp`, `nop` and `mov eax`.
const ADDI: u8 = 1;
const LOADR: u8 = 2;
const MOVE: u8 = 3;
const DEC: u8 = 4;
const JNZ: u8 = 5;
const CALL: u8 = 0xe8;
const JMP: u8 = unit::JMP;
const NOP: u8 = 0x90;
const MOV_EAX: u8 = 0xb8;
/// What raises a floating-point exception.
const RAISE: u8 = 6;
const ZF: u64 = 1 << 6;

/// Makes units of at most this many instructions.
struct Translator {
    limit: usize,
    plan: Plan,
}

impl Translator {
    fn home(&self, register: u32) -> u8 {
        match self.plan.map.x[register as usize] {
            Home::Reg(register) => register,
            Home::Slot => panic!("X{register} is in memory"),
        }
    }
}

fn call(out: &mut Unit, id: Stub) {
    out.code.push(CALL);
    out.relocs.push(Reloc::Stub {
        at: out.code.len() as u32,
        id,
    });
    out.code.extend([0; 4]);
}

fn exit(out: &mut Unit, to: u32) {
    while out.code.len() % 4 != 3 {
        out.code.push(NOP);
    }
    out.exits.push(Exit {
        host: out.code.len() as u32,
        target: i64::from(to) * 4,
    });
    out.code.extend([JMP, 0, 0, 0, 0]);
}

impl Translate for Translator {
    fn translate(&mut self, words: &[u32], va: u64, entry: u32, ctx: Ctx, out: &mut Unit) -> bool {
        assert_eq!(ctx.has(Ctx::FP_ONE_NAN), entry > FPCR_AT, "at {entry}");
        out.entries.push(EntryPoint {
            word: entry,
            host: 0,
        });
        let mut at = entry;
        let mut open = true;
        while open && ((at - entry) as usize) < self.limit {
            let word = words[at as usize];
            let (op, operand, register) = (word >> 24, word >> 5 & 0xffff, word & 31);
            let host = out.code.len() as u32;
            // At the first byte, where the stubs' calls are, everything can be started again.
            let (mut commit, mut len) = (1, 1);
            match op {
                FLOAT => {
                    out.code.push(RAISE);
                }
                FLOAT_ADD if at as usize + 1 < words.len() => {
                    let (next, register) = (words[at as usize + 1], self.home(1));
                    assert_eq!(next >> 24, ADD);
                    out.code.extend([RAISE, ADDI, register, (next >> 5) as u8]);
                    len = 2;
                }
                ADD => {
                    out.code.extend([ADDI, self.home(register), operand as u8]);
                    commit = 3;
                }
                LOAD => {
                    out.code
                        .extend([LOADR, 0, self.home(0), MOVE, self.home(register), 0]);
                    commit = 6;
                }
                OP => call(out, Stub::Op(7)),
                MEM => call(out, Stub::Mem(8)),
                TLBI => call(out, Stub::Tlbi),
                MRS => {
                    call(out, Stub::SysRead);
                    out.code.extend([MOVE, self.home(register), 0]);
                }
                MSR => {
                    out.code.extend([MOVE, 0, self.home(register)]);
                    commit = 4;
                    call(out, Stub::SysWrite);
                }
                LOOP => {
                    out.code.extend([DEC, self.home(register), JNZ, 0]);
                    commit = 2;
                    let from = out.code.len();
                    exit(out, at + 1);
                    out.code[from - 1] = (out.code.len() - from) as u8;
                    exit(out, operand);
                    open = false;
                }
                B => {
                    exit(out, operand);
                    open = false;
                }
                BR => {
                    let to = va as u32 + operand * 4;
                    out.code.push(MOV_EAX);
                    out.code.extend(to.to_le_bytes());
                    out.code.push(JMP);
                    out.relocs.push(Reloc::Stub {
                        at: out.code.len() as u32,
                        id: Stub::Lookup,
                    });
                    out.code.extend([0; 4]);
                    commit = 5;
                    open = false;
                }
                _ => {
                    call(
                        out,
                        if op == SVC {
                            Stub::Svc
                        } else {
                            Stub::Undefined
                        },
                    );
                    open = false;
                }
            }
            let row = Row {
                host,
                word: at,
                len,
                flags: FlagsAt::Saved,
                map: MapId::PLAN,
                commit,
            };
            out.side.push(row);
            if op == ADD {
                // A row of its own for what comes after the addition, which must not be done again.
                out.side.push(Row {
                    host: out.code.len() as u32,
                    commit: 0,
                    ..row
                });
                out.code.push(NOP);
            }
            at += u32::from(len);
        }
        if open {
            exit(out, at);
        }
        out.used = core::iter::once(entry..at).collect();
        true
    }

    fn operate(&mut self, number: u16, cpu: &mut Cpu, _: u32) {
        assert!([0, 7].contains(&number));
        cpu.x[3] += cpu.x[0];
    }

    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), (u64, bool)> {
        assert_eq!(number, 8);
        let mut value = [0; 8];
        host.read(vcpu, vcpu.cpu.x[0], &mut value)
            .map_err(|va| (va, false))?;
        vcpu.cpu.x[(word & 31) as usize] = u64::from_le_bytes(value);
        Ok(())
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        (word >> 24 == LOAD).then_some(Reach {
            va: vcpu.cpu.x[0],
            bytes: 8,
            write: false,
        })
    }
}

struct Machine<'a> {
    cache: &'a Cache,
    stubs: Stubs,
    expected: Vec<Seen>,
    /// Addresses that can be read. Others fault once.
    mapped: BTreeSet<u64>,
    faults: u32,
    /// Host instructions run, and at how many the interrupt comes.
    steps: u64,
    interrupt_at: u64,
    interrupts: u32,
    written: Option<u64>,
    /// A unit was dropped since the last entry, so no return address may be left.
    dropped: bool,
    ctx: Ctx,
}

const SENTINEL: u64 = 0x7000;

impl Machine<'_> {
    fn check(&self, vcpu: &Vcpu) {
        let now = seen(&vcpu.cpu);
        assert!(
            self.expected.contains(&now),
            "{now:x?} is no state of the program"
        );
    }

    /// Runs host code until it leaves.
    fn execute(&mut self, frame: &mut Frame) -> Left {
        let returns = &mut frame.gpr[usize::from(RETURNS)];
        if core::mem::take(&mut self.dropped) {
            assert_eq!(*returns, SENTINEL, "a return address into a dropped unit");
        }
        // As if this stay had called something.
        *returns -= 16;
        loop {
            if self.steps == self.interrupt_at {
                self.interrupt_at = u64::MAX;
                return Left::Interrupted;
            }
            self.steps += 1;
            let [op, a, b] = bytes(frame.rip);
            let gpr = &mut frame.gpr;
            let (a, b) = (usize::from(a), usize::from(b));
            match op {
                NOP => frame.rip += 1,
                RAISE => return Left::Float,
                ADDI => {
                    gpr[a] += b as u64;
                    frame.rip += 3;
                }
                LOADR if !self.mapped.contains(&gpr[b]) => {
                    let access = Access {
                        va: gpr[b],
                        write: false,
                    };
                    // Every other time as x86 does for an address that is not aligned.
                    return Left::Fault((self.faults % 2 == 0).then_some(access));
                }
                LOADR => {
                    gpr[a] = memory(gpr[b]);
                    frame.rip += 3;
                }
                MOVE => {
                    gpr[a] = gpr[b];
                    frame.rip += 3;
                }
                DEC => {
                    gpr[a] -= 1;
                    frame.eflags = frame.eflags & !ZF | if gpr[a] == 0 { ZF } else { 0 };
                    frame.rip += 2;
                }
                JNZ => frame.rip += 2 + if frame.eflags & ZF == 0 { a as u64 } else { 0 },
                MOV_EAX => {
                    gpr[0] = u32::from_le_bytes(bytes(frame.rip + 1)).into();
                    frame.rip += 5;
                }
                CALL | JMP => {
                    let distance = i32::from_le_bytes(bytes(frame.rip + 1));
                    frame.rip += 5;
                    let to = frame.rip.wrapping_add_signed(distance.into());
                    if let Some(stub) = to.checked_sub(self.stubs.0).filter(|&at| at < 9) {
                        return Left::Stub(STUBS[stub as usize]);
                    }
                    assert_eq!(op, JMP);
                    frame.rip = to;
                }
                _ => panic!("host code {op:x}"),
            }
            if frame.eflags & Frame::TRAP != 0 {
                return Left::Interrupted;
            }
        }
    }
}

fn bytes<const N: usize>(at: u64) -> [u8; N] {
    // SAFETY: the tests run one thread, and only code the cache placed.
    unsafe { (at as *const [u8; N]).read() }
}

impl Host for Machine<'_> {
    unsafe fn enter(&mut self, vcpu: &mut Vcpu, frame: &mut Frame) -> Left {
        // Nor one to a unit that takes numbers otherwise.
        let ctx = vcpu.cpu.float_ctx();
        self.dropped |= core::mem::replace(&mut self.ctx, ctx) != ctx;
        assert_eq!(
            frame.mxcsr >> 13 & 3,
            u64::from(vcpu.cpu.fpcr >> 22 & 3) * 2
        );
        let left = self.execute(frame);
        frame.eflags &= !Frame::TRAP;
        left
    }

    fn empty_returns(&self, _: bool) -> u64 {
        SENTINEL
    }

    fn space(&self, _: &Vcpu) -> SpaceId {
        SpaceId(1)
    }

    fn code_page(
        &mut self,
        _: &Vcpu,
        va: u64,
        to: &mut [u32; PAGE_WORDS],
    ) -> Result<CodePage, Fault> {
        if va & !0x3fff != PAGE {
            return Err(Fault(4));
        }
        to[..PROGRAM.len()].copy_from_slice(&PROGRAM);
        Ok(CodePage {
            words: PAGE_WORDS,
            frame: FRAME,
            space: SpaceId(1),
        })
    }

    fn exception(&mut self, vcpu: &mut Vcpu, exception: Exception) -> Next {
        self.check(vcpu);
        match exception {
            Exception::Svc(1) => {
                vcpu.cpu.x[5] += 1;
                Next::Resume
            }
            Exception::Svc(2) => Next::Leave,
            Exception::Unaligned(Access { va, write }) => {
                assert_eq!(self.faults % 2, 1, "the CPU told the address");
                self.data_fault(vcpu, va, write)
            }
            other => panic!("{other:?}"),
        }
    }

    fn data_fault(&mut self, vcpu: &mut Vcpu, va: u64, write: bool) -> Next {
        self.check(vcpu);
        assert_eq!((va, write), (vcpu.cpu.x[0], false));
        self.faults += 1;
        self.mapped.insert(va);
        Next::Resume
    }

    fn sys_read(&mut self, vcpu: &mut Vcpu, register: SysReg) -> Option<u64> {
        self.check(vcpu);
        Some(700 + u64::from(register.0))
    }

    fn sys_write(&mut self, vcpu: &mut Vcpu, register: SysReg, value: u64) -> Option<Next> {
        self.check(vcpu);
        assert_eq!((register, self.written.replace(value)), (SysReg(9), None));
        Some(Next::Resume)
    }

    fn maintain(&mut self, vcpu: &mut Vcpu, _: u32, _: u64) -> Next {
        self.check(vcpu);
        // Drops the unit that asks for it, and waits until nobody is in it.
        let moment = self.cache.drop_frame(FRAME);
        assert!(!self.cache.passed(moment));
        self.cache.quiet(0);
        self.dropped = true;
        assert!(self.cache.passed(moment));
        Next::Resume
    }

    fn synchronize(&mut self, _: &mut Vcpu, _: u32) -> Next {
        Next::Leave
    }

    fn wait(&mut self, _: &mut Vcpu, _: u32) -> Next {
        Next::Leave
    }

    fn interrupted(&mut self, vcpu: &mut Vcpu) -> Next {
        self.check(vcpu);
        self.interrupts += 1;
        Next::Resume
    }

    fn read(&mut self, _: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        if !self.mapped.contains(&va) {
            return Err(va);
        }
        to.copy_from_slice(&memory(va).to_le_bytes());
        Ok(())
    }

    /// There is none.
    fn call_others(&mut self) {}

    fn write(&mut self, _: &Vcpu, va: u64, _: &[u8]) -> Result<(), u64> {
        Err(va)
    }
}

fn area(len: usize) -> Area {
    #[repr(C, align(64))]
    #[derive(Clone)]
    struct Line([u8; 64]);
    let memory = Vec::leak(vec![Line([0; 64]); len / 64]);
    let write = NonNull::from(&mut *memory).cast::<u8>();
    // SAFETY: leaked, so it lives for ever, and nothing else has it.
    unsafe { Area::new(write, write.as_ptr() as u64, len) }.unwrap()
}

/// Runs the program, and returns how many host instructions that took.
fn run(limit: usize, code: usize, interrupt_at: u64) -> u64 {
    let level = || Level {
        code: area(code),
        tables: area(4096),
    };
    let (user, kernel) = (level(), level());
    // Before the code area's first byte: nothing runs there.
    let at = user.code.start() - 64;
    let (addresses, stubs) = (Stubs(at), Stubs(at));
    let cache = Cache::new(user, kernel, 1, 16);
    let plan = Plan::new(Features::default());
    let mut machine = Machine {
        cache: &cache,
        stubs,
        expected: expected(),
        mapped: BTreeSet::new(),
        faults: 0,
        steps: 0,
        interrupt_at,
        interrupts: 0,
        written: None,
        dropped: false,
        ctx: Ctx(0),
    };
    let mut vcpu = Vcpu::RESET;
    vcpu.cpu.x[8] = X8;
    vcpu.cpu.pc = PAGE;
    let mut translator = Translator {
        limit,
        plan: plan.clone(),
    };
    let mut runtime = Runtime::new(&cache, &addresses, &plan, 0);
    let stopped = runtime.run(&mut vcpu, &mut machine, &mut translator);
    assert_eq!(stopped, Stopped::Left);
    assert_eq!(Some(&seen(&vcpu.cpu)), machine.expected.last());
    assert_eq!(machine.written, Some(vcpu.cpu.x[0]));
    assert_eq!(machine.faults, 4, "each address once");
    assert_eq!(runtime.float_traps(), 3);
    if interrupt_at < machine.steps {
        assert_eq!(machine.interrupts, 1, "interrupted at {interrupt_at}");
    }
    machine.steps
}

#[test]
fn a_program_runs_as_its_instructions_say_however_it_is_cut() {
    for limit in 1..=PROGRAM.len() {
        run(limit, 1 << 16, u64::MAX);
    }
}

#[test]
fn an_interrupt_at_any_host_instruction_finds_an_exact_state() {
    for limit in [1, 3, 15] {
        for at in 0..run(limit, 1 << 16, u64::MAX) {
            run(limit, 1 << 16, at);
        }
    }
}

#[test]
fn an_access_that_is_not_canonical_faults_at_the_first_such_address() {
    let first = |va, bytes| {
        not_canonical(Reach {
            va,
            bytes,
            write: false,
        })
    };
    let (end, start) = (1 << 47, !0 << 47);
    assert_eq!(first(end - 8, 8), None);
    assert_eq!(first(end - 8, 16), Some(end));
    assert_eq!(first(end - 1, 2), Some(end));
    assert_eq!(first(end, 1), Some(end));
    assert_eq!(first(start - 1, 8), Some(start - 1));
    assert_eq!((first(start, 16), first(u64::MAX, 16)), (None, None));
}

#[test]
fn a_program_larger_than_its_room_still_runs() {
    // Each unit takes 64 bytes at least, and there are up to 25 of them.
    for lines in 2..25 {
        run(1, 64 * lines, u64::MAX);
    }
}
