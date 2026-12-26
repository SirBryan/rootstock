//! Tests of the monitor's own machinery, on the machine itself. `run-vm`'s tests start the monitor
//! with [`ENTRY`] as the ARM entry and a test's number as X0, and read the log.
use crate::layout::PAGE;
use crate::paging::{self, DATA, map};
use crate::percpu::{me, taken};
use crate::traps::Frame;
use crate::{apic, heap, log, start, x86};
use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering::*};

/// No ARM system starts here: it is not even a multiple of 4.
pub(crate) const ENTRY: u64 = u64::MAX;

pub(crate) fn run(number: u32, test: u64) -> ! {
    match test {
        1 => machinery(number),
        2 => overflow(number),
        3 => nested(number),
        4 => x86::halt(),
        5 => together(),
        _ => log::crash(format_args!("no self-test {test}")),
    }
}

/// Lets nobody on before all are here.
fn meet() {
    static HERE: AtomicU32 = AtomicU32::new(0);
    let cpus = start::boot().cpus;
    let round = HERE.fetch_add(1, AcqRel) / cpus;
    while HERE.load(Acquire) / cpus == round {
        core::hint::spin_loop();
    }
}

macro_rules! same {
    ($a:expr, $b:expr) => {
        let (a, b) = ($a as u64, $b as u64);
        if a != b {
            log::crash(format_args!("{}: {a:#x}, not {b:#x}", stringify!($a)));
        }
    };
}

/// Says hello from each vCPU, takes a page fault and interrupts of each kind on a stack that has no
/// room below `rsp`, and ends the machine.
fn machinery(number: u32) -> ! {
    log::log!("hello from vCPU {number}");
    same!(me().number, number);
    meet();
    let stack = return_stack(number);
    fault(stack);
    meet();
    requests(number);
    meet();
    timer();
    from_the_vmm(number);
    meet();
    if number == 0 {
        log::log!("all well");
        x86::call_vmm(abi::Call::Off);
    }
    x86::halt()
}

/// One page of memory in the vCPU's own corner of the slot, between unmapped ones, which ARM code's
/// return stack would lie in. Gives its start.
fn return_stack(number: u32) -> u64 {
    let slot = start::image() >> 39 << 39;
    let at = slot + (400 << 30) + u64::from(number) * 0x10000;
    let Some(frame) = heap::zeroed(0) else {
        log::crash(format_args!("no memory"))
    };
    static ONE: crate::lock::Lock<()> = crate::lock::Lock::new(());
    let _one = ONE.lock();
    // SAFETY: nothing else is in that part of the slot, and one vCPU at a time adds to the tables.
    let done = unsafe { map(x86::read_cr3() & paging::ADDRESS, at, frame, PAGE, DATA) };
    if let Err(e) = done {
        log::crash(format_args!("no return stack: {e:?}"));
    }
    at
}

/// A page fault where `rsp` is the very start of a page with nothing below: a push there would be a
/// double fault. Every register but the one that the handler changes keeps its value.
fn fault(stack: u64) {
    me().hook.set(Some(|f: &mut Frame| {
        if f.vector != 14 || f.error != 2 || f.rsp != x86::read_cr2() + PAGE - 8 {
            return false;
        }
        f.rip = f.rbx;
        f.rax += 1;
        true
    }));
    let mut a: u64 = 41;
    let missing = stack - PAGE + 8;
    let mut registers = [0u64; 12];
    // SAFETY: the store faults and is never done; the handler goes on behind it. `rsp` is put back,
    // and nothing uses the stack meanwhile.
    unsafe {
        asm!(
            "push rbx", "push rbp",
            "mov [r15 + 88], rsp",
            "mov rsp, rcx",
            "lea rbx, [rip + 2f]",
            "mov rbp, 5", "mov rsi, 6", "mov rdi, 7", "mov r8, 8", "mov r9, 9",
            "mov r10, 10", "mov r11, 11", "mov r12, 12", "mov r13, 13", "mov r14, 14",
            "mov qword ptr [rdx], 0",
            "ud2",
            "2:",
            "mov rsp, [r15 + 88]",
            "mov [r15], rbp", "mov [r15 + 8], rsi", "mov [r15 + 16], rdi", "mov [r15 + 24], r8",
            "mov [r15 + 32], r9", "mov [r15 + 40], r10", "mov [r15 + 48], r11",
            "mov [r15 + 56], r12", "mov [r15 + 64], r13", "mov [r15 + 72], r14",
            "pop rbp", "pop rbx",
            inout("rax") a,
            in("rcx") stack,
            in("rdx") missing,
            in("r15") &raw mut registers,
            out("rsi") _, out("rdi") _, out("r8") _, out("r9") _, out("r10") _, out("r11") _,
            out("r12") _, out("r13") _, out("r14") _,
        );
    }
    me().hook.set(None);
    same!(a, 42);
    for (n, value) in registers[..10].iter().enumerate() {
        same!(*value, n as u64 + 5);
    }
}

/// Every vCPU interrupts the next, a thousand times, and sleeps until its own has come.
fn requests(number: u32) {
    let next = (number + 1) % start::boot().cpus;
    let before = taken(apic::REQUEST);
    for round in 1..=1000 {
        apic::send(next, apic::REQUEST);
        while taken(apic::REQUEST) - before < round {
            x86::sleep();
        }
        meet();
    }
    same!(taken(apic::REQUEST) - before, 1000);
}

/// The timer comes, and not early.
fn timer() {
    for step in 1..=20 {
        let before = taken(apic::TIMER);
        let at = x86::rdtsc() + step * start::boot().tsc_hz / 100_000;
        apic::deadline(at);
        while taken(apic::TIMER) == before {
            x86::sleep();
        }
        if x86::rdtsc() < at {
            log::crash(format_args!("the timer came early"));
        }
    }
}

/// The VMM raises a line; the vCPU it is sent to finds the bit.
fn from_the_vmm(number: u32) {
    let cpus = start::boot().cpus;
    if number == 0 {
        log::shared().irq_cpu.store(cpus - 1, Release);
        log::log!("raise line 70");
    }
    if number == cpus - 1 {
        while taken(abi::VECTOR) == 0 {
            x86::sleep();
        }
        same!(log::shared().raised[1].swap(0, AcqRel), 1 << 6);
        same!(log::shared().level[1].load(Acquire), 1 << 6);
        log::log!("line 70 is up");
    }
}

/// A stack that runs over ends in a crash with a message.
fn overflow(number: u32) -> ! {
    #[expect(unconditional_recursion, reason = "running out of stack is the test")]
    fn deeper(n: u64) -> u64 {
        core::hint::black_box(deeper(core::hint::black_box(n) + 1)) + 1
    }
    if number == 0 {
        log::log!("depth {}", deeper(0));
    }
    x86::halt()
}

/// A fault inside the handler of a fault ends in a crash that names the second.
fn nested(number: u32) -> ! {
    if number == 0 {
        me().hook.set(Some(|_: &mut Frame| {
            // SAFETY: the address is not canonical; the load faults, as the test wants.
            let _ = unsafe { ((1u64 << 63) as *const u8).read_volatile() };
            true
        }));
        // SAFETY: raises the exception the hook is there for.
        unsafe { asm!("ud2") };
    }
    x86::halt()
}

/// Every vCPU crashes at once, with a message that takes the first one 5 ms to write.
fn together() -> ! {
    struct Slow;
    impl core::fmt::Display for Slow {
        fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
            let until = x86::rdtsc() + start::boot().tsc_hz / 200;
            while x86::rdtsc() < until {
                core::hint::spin_loop();
            }
            f.write_str("to the last word")
        }
    }
    meet();
    log::crash(format_args!("{Slow}"))
}
