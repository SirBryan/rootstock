//! Small ARM programs, through the runtime and the translator, on every vCPU at once and at both
//! exception levels.
use alloc::boxed::Box;

use cache::PAGE as ARM_PAGE;
use runtime::{Host, Stopped};
use state::Vcpu;
use unit::Ctx;
use xlate::Translator;

use super::arm::*;
use super::meet;
use crate::vcpus::{self, El};
use crate::{apic, guest, host, log, start, x86};

/// How a program says that all was well, and that it was not.
const WELL: u32 = 7;
const WRONG: u32 = 1;

struct Bench {
    number: u32,
    el: El,
    vcpu: &'static mut Vcpu,
    translator: Translator,
}

/// 1 MiB of the RAM is each vCPU's.
fn own(number: u32) -> u64 {
    start::boot().ram.at + (u64::from(number) << 20)
}

/// And this is everyone's.
fn shared() -> u64 {
    own(abi::MAX_CPUS)
}

/// Writes a program, or data, of less than an ARM page, and drops what was made of the old one.
fn load(at: u64, words: &[u32]) {
    let mut host = host::Monitor::new();
    for (to, word) in (at..).step_by(4).zip(words) {
        assert_eq!(host.write(&NOBODY, to, &word.to_le_bytes()), Ok(()));
    }
    host::cache().drop_frame(at & !(ARM_PAGE - 1));
}

/// With the ARM MMU off, the monitor's accesses don't depend on a vCPU's state.
static NOBODY: Vcpu = Vcpu::RESET;

impl Bench {
    /// Runs from `pc` with these registers, to an `svc` with [`WELL`].
    fn run(&mut self, pc: u64, registers: &[(usize, u64)]) {
        self.vcpu.cpu.pc = pc;
        self.vcpu.private.ctx = match self.el {
            El::El0 => Ctx(0),
            El::El1 => Ctx::EL1,
        };
        for &(at, value) in registers {
            self.vcpu.cpu.x[at] = value;
        }
        let stopped = host::run(self.vcpu, &mut self.translator);
        assert_eq!(stopped, Stopped::Left);
        // An `svc` is done when it raises its exception.
        let mut word = [0; 4];
        let at = self.vcpu.cpu.pc;
        assert_eq!(host::Monitor::new().read(&NOBODY, at, &mut word), Ok(()));
        let (word, x) = (u32::from_le_bytes(word), &self.vcpu.cpu.x);
        assert_eq!(word, svc(WELL), "at {at:#x} with {x:x?}");
    }
}

pub(super) fn run(number: u32) -> ! {
    if number == 0 {
        host::make();
    }
    meet();
    // SAFETY: this vCPU's own, and the only reference to it.
    let vcpu = unsafe { &mut *vcpus::vcpu(number, El::El1) };
    let mut b = Bench {
        number,
        el: El::El0,
        vcpu,
        translator: host::translator(),
    };
    by_hand(&b);
    for el in [El::El0, El::El1] {
        b.el = el;
        for (name, test) in [
            ("calls", calls as fn(&mut Bench)),
            ("recursion", recursion),
            ("own code changed", own_code),
            ("shared code changed", shared_code),
            ("sleepers", sleepers),
        ] {
            meet();
            if number == 0 {
                log::log!("{el:?}: {name}");
            }
            test(&mut b);
        }
    }
    meet();
    if number != 0 {
        x86::halt();
    }
    log::log!("all well");
    // PSCI's SYSTEM_OFF.
    load(own(0), &[movz(0, 0x8400, 16), add(0, 0, 8), HVC]);
    b.run(own(0), &[]);
    log::crash(format_args!("the machine is still on"))
}

/// The monitor's own accesses to the ARM system's memory.
fn by_hand(b: &Bench) {
    let mut host = host::Monitor::new();
    let ram = start::boot().ram;
    let bytes: Box<[u8]> = (0..64).map(|n| n + 64 * (b.number as u8 & 3)).collect();
    let at = own(b.number);
    for offset in 0..9 {
        for len in 0..40 {
            let bytes = &bytes[offset..offset + len];
            assert_eq!(host.write(&NOBODY, at + offset as u64, bytes), Ok(()));
            let mut back = [0xee; 40];
            let to = &mut back[..len];
            assert_eq!(host.read(&NOBODY, at + offset as u64, to), Ok(()));
            assert_eq!(to, bytes);
        }
    }
    let end = ram.at + ram.len;
    for (from, bad) in [
        (end - 3, end),
        (end, end),
        (ram.at - 5, ram.at - 5),
        (u64::MAX - 1, u64::MAX - 1),
    ] {
        assert_eq!(host.read(&NOBODY, from, &mut [0; 8]), Err(bad));
        assert_eq!(host.write(&NOBODY, from, &[1; 8]), Err(bad));
    }
    assert!(guest::ram(end - 1).is_some());
}

/// A loop over a call and a return, in one unit or several.
fn calls(b: &mut Bench) {
    let at = own(b.number);
    let program = [
        bl(4),
        sub(0, 0, 1),
        cbnz(0, -2),
        svc(WELL),
        add(1, 1, 3), // the function
        RET,
    ];
    load(at, &program);
    // Interrupts come along the way.
    apic::deadline(x86::rdtsc() + 100_000);
    b.run(at, &[(0, 50_000), (1, 0)]);
    assert_eq!(b.vcpu.cpu.x[1], 150_000);
    assert_eq!(b.vcpu.cpu.x[30], at + 4);
}

/// More calls inside one another than the return stack holds.
fn recursion(b: &mut Bench) {
    const DEPTH: u64 = 10_000;
    let at = own(b.number);
    let program = [
        bl(2),
        svc(WELL),
        cbz(0, 8), // the function, with a stack of its own in x9
        str(30, 9, 0),
        add(9, 9, 8),
        sub(0, 0, 1),
        bl(-4),
        sub(9, 9, 8),
        ldr(30, 9, 0),
        add(1, 1, 1),
        RET,
        RET,
    ];
    load(at, &program);
    let stack = at + 2 * ARM_PAGE;
    b.run(at, &[(0, DEPTH), (1, 0), (9, stack)]);
    assert_eq!((b.vcpu.cpu.x[1], b.vcpu.cpu.x[9]), (DEPTH, stack));
}

/// A function that returns `n`.
fn function(n: u32) -> [u32; 2] {
    [movz(1, n, 0), RET]
}

/// Each vCPU changes a function of its own again and again, and runs what it has written. All wait
/// for one another, all the time.
fn own_code(b: &mut Bench) {
    const TIMES: u64 = 300;
    let at = own(b.number);
    let function_at = at + ARM_PAGE;
    let to_function = (ARM_PAGE / 4) as i32;
    let program = [
        add(2, 2, 1 << 5),
        str_w(2, 3),
        ic_ivau(3),
        DSB_ISH,
        ISB,
        bl(to_function - 5),
        add(4, 4, 1),
        sub_reg(5, 1, 4),
        cbnz(5, 4),
        sub(0, 0, 1),
        cbnz(0, -10),
        svc(WELL),
        svc(WRONG),
    ];
    load(at, &program);
    load(function_at, &function(0));
    let word = u64::from(function(0)[0]);
    b.run(at, &[(0, TIMES), (2, word), (3, function_at), (4, 0)]);
    assert_eq!(b.vcpu.cpu.x[1], TIMES);
}

/// One vCPU changes a function that all others run, and tells which one it is once the `dsb` is done.
/// Nobody may run an older one after that. The others begin in a loop inside one unit, which only an
/// interrupt ends.
fn shared_code(b: &mut Bench) {
    const TIMES: u64 = 300;
    let at = shared();
    let (function_at, told_at) = (at + ARM_PAGE, at + 2 * ARM_PAGE);
    let to_function = (ARM_PAGE / 4) as i32;
    let writer = [
        add(2, 2, 1 << 5),
        str_w(2, 3),
        ic_ivau(3),
        DSB_ISH,
        ISB,
        add(4, 4, 1),
        str(4, 6, 0),
        sub(0, 0, 1),
        cbnz(0, -8),
        svc(WELL),
    ];
    const READER: i32 = 32;
    let reader = [
        ldr(7, 6, 0),
        cbz(7, -1),
        ldr(7, 6, 0), // from here on, again and again
        bl(to_function - READER - 3),
        sub_reg(8, 1, 7),
        sign(8, 8),
        cbnz(8, 4),
        sub_reg(8, 7, 9),
        cbnz(8, -6),
        svc(WELL),
        svc(WRONG),
    ];
    let reader_at = at + READER as u64 * 4;
    if b.number == 0 {
        load(at, &writer);
        load(reader_at, &reader);
        load(function_at, &function(0));
        load(told_at, &[0, 0]);
    }
    meet();
    if b.number == 0 {
        let word = u64::from(function(0)[0]);
        b.run(
            at,
            &[
                (0, TIMES),
                (2, word),
                (3, function_at),
                (4, 0),
                (6, told_at),
            ],
        );
    } else {
        b.run(reader_at, &[(1, 0), (6, told_at), (9, TIMES)]);
        assert_eq!(b.vcpu.cpu.x[1], TIMES);
    }
}

/// A vCPU that sleeps holds nobody up, and an interrupt wakes it. The first one changes code
/// meanwhile, and so waits for all that are awake.
fn sleepers(b: &mut Bench) {
    if b.number == 0 {
        own_code(b);
        return;
    }
    let at = own(b.number);
    load(at, &[WFI, add(1, 1, 1), svc(WELL)]);
    apic::deadline(x86::rdtsc() + start::boot().tsc_hz / 200);
    b.run(at, &[(1, 5)]);
    assert_eq!(b.vcpu.cpu.x[1], 6);
}
