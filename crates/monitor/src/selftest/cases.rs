//! What an ordinary x86-64 kernel pays, as a guest of the same host, for what the measuring programs `timer`, `wake` and
//! `events` of `bare` do on ARM: `cargo xtask case` shows both. The parts have the same names, and are written alike.
//!
//! It is a kernel of its own as far as that matters: its gates, its handlers, which do no more than they must, and an end
//! of the interrupt in memory, as systems do it on KVM.
use core::arch::{asm, global_asm};
use core::hint::{black_box, spin_loop};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use super::{end, meet};
use crate::paging::{ADDRESS, DATA, GLOBAL, USER_TEXT, entry, map};
use crate::percpu::{KERNEL_CODE, PerCpu, Pointer, me, number, taken, window};
use crate::x86::{self, invlpg, rdtsc, sleep};
use crate::{apic, heap, layout::PAGE, log, start};

const SAMPLES: usize = 256;
/// More than the second cache of any CPU that this is for.
const CACHES: u64 = 4 << 20;
/// The flags of the serial port that `run-vm` has.
const FLAGS: u64 = 0x0900_0018;

fn say(name: &str, all: &mut [u64; SAMPLES], times: u64) {
    all.sort_unstable();
    let [least, middle, most] = [0, SAMPLES / 2, SAMPLES - 1].map(|n| {
        let ps = u128::from(all[n]) * 1_000_000_000_000 / u128::from(start::boot().tsc_hz * times);
        (ps / 1000, ps % 1000 / 100)
    });
    log::log!(
        "{name}: {}.{} ns, {}.{} to {}.{}, of {SAMPLES}",
        middle.0,
        middle.1,
        least.0,
        least.1,
        most.0,
        most.1
    );
}

/// The time-stamp counter, read neither before nor after its turn.
fn now() -> u64 {
    // SAFETY: only waits.
    unsafe { asm!("lfence", options(nostack, preserves_flags)) };
    rdtsc()
}

/// As often as there is room for: what `once` says it took.
fn sample(name: &str, times: u64, mut once: impl FnMut() -> u64) {
    once();
    let mut all = [0; SAMPLES];
    all.fill_with(once);
    say(name, &mut all, times);
}

fn measure(name: &str, times: u64, mut each: impl FnMut()) {
    sample(name, times, || {
        let since = now();
        each();
        now() - since
    });
}

/// Memory of that size.
fn caches() -> *const u8 {
    match heap::zeroed(CACHES.ilog2() as usize - 12) {
        Some(memory) => heap::reach(memory),
        None => log::crash(format_args!("no memory")),
    }
}

/// Reads that many bytes of [`caches`].
fn read(memory: *const u8, bytes: u64) {
    for at in (0..bytes).step_by(64) {
        let at = memory.wrapping_add(at as usize);
        // SAFETY: memory of ours, of that length.
        black_box(unsafe { at.read_volatile() });
    }
}

fn us(n: u64) -> u64 {
    n * start::boot().tsc_hz / 1_000_000
}

pub(super) fn timer(number: u32) -> ! {
    let far = us(4_000_000);
    measure("a deadline put off", 100, || {
        for _ in 0..100 {
            apic::deadline(rdtsc() + far);
        }
    });
    let mut left = far / 2;
    measure("an earlier deadline", 100, || {
        for _ in 0..100 {
            left -= us(16);
            apic::deadline(rdtsc() + left);
        }
    });
    take_over();
    measure(
        "a deadline that comes, taken, ended and put off",
        20,
        || {
            for _ in 0..20 {
                let before = taken(apic::TIMER);
                apic::deadline(rdtsc() + 1);
                while taken(apic::TIMER) == before {
                    x86::interrupts_for_a_moment();
                }
                apic::deadline(rdtsc() + far);
            }
        },
    );
    apic::deadline(0);
    end(number)
}

pub(super) fn wake(number: u32) -> ! {
    static ASLEEP: AtomicU64 = AtomicU64::new(0);
    static WOKE: AtomicU64 = AtomicU64::new(0);
    take_over();
    if number == 0 {
        let memory = caches();
        for (name, reads) in [("at once, warm", 0), ("at once, cold", CACHES)] {
            sample(name, 1, || {
                read(memory, reads);
                apic::send(0, apic::REQUEST);
                let since = now();
                sleep();
                now() - since
            });
        }
    }
    meet();
    let mut round = 0;
    for (name, gap, alone) in [
        ("after 20 us", 20, false),
        ("after 200 us", 200, false),
        ("after 1 ms", 1_000, false),
        ("after 5 ms", 5_000, false),
        ("the send alone, after 1 ms", 1_000, true),
    ] {
        if number == 0 {
            sample(name, 1, || {
                round += 1;
                while ASLEEP.load(SeqCst) != round {
                    spin_loop();
                }
                let since = now();
                while now() - since < us(gap) {
                    spin_loop();
                }
                WOKE.store(0, SeqCst);
                let sent = now();
                apic::send(1, apic::REQUEST);
                let went = now();
                while WOKE.load(SeqCst) == 0 {
                    spin_loop();
                }
                if alone {
                    went - sent
                } else {
                    WOKE.load(SeqCst) - sent
                }
            });
        } else {
            // As many as `sample` has, and the first.
            for _ in 0..=SAMPLES {
                round += 1;
                let before = taken(apic::REQUEST);
                ASLEEP.store(round, SeqCst);
                while taken(apic::REQUEST) == before {
                    sleep();
                }
                WOKE.store(now(), SeqCst);
            }
        }
    }
    end(number)
}

/// Where the case has its pages: far from all that is the monitor's.
fn place(page: u64) -> u64 {
    (start::image() >> 39 << 39) + (505 << 30) + page * PAGE
}
/// Ring 3's code, a page of data, and one that isn't there.
const CODE: u64 = 0;
const LOADED: u64 = 1;
const NOTHING: u64 = 2;

/// How many vCPUs run code that reads the page, and how many have dropped it at the last change.
static READERS: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// The calls and faults of the first vCPU, which its handlers count.
static TRAPS: AtomicU64 = AtomicU64::new(0);

// The handlers. The exceptions' stack holds the error code, and where to go on.
global_asm!(
    ".globl case_fault", "case_fault:",
    "inc qword ptr [rip + {traps}]",
    "add rsp, 8",
    // Behind the load, which has 3 bytes.
    "add qword ptr [rsp], 3",
    "iretq",
    ".globl case_call", "case_call:",
    "inc qword ptr [rip + {traps}]",
    // Ring 3's last call goes back to who entered it.
    "test esi, esi",
    "jz 2f",
    "sysretq",
    "2: jmp r12",
    ".irp vector, 0xe1, 0xe2, 0xe3",
    ".balign 16",
    ".globl case_interrupt_\\vector", "case_interrupt_\\vector:",
    "push rdi",
    "mov edi, \\vector",
    "jmp 3f",
    ".endr",
    "3:",
    ".irp register, rax, rcx, rdx, rsi, r8, r9, r10, r11",
    "push \\register",
    ".endr",
    "cld",
    // 5 words from the CPU and 9 from here: the stack is aligned.
    "call {interrupt}",
    ".irp register, r11, r10, r9, r8, rsi, rdx, rcx, rax, rdi",
    "pop \\register",
    ".endr",
    "iretq",
    // Ring 3's code: esi times, with the address rdi.
    ".globl case_calls", "case_calls:",
    "2: dec esi",
    "syscall",
    "jmp 2b",
    ".globl case_loads", "case_loads:",
    "2: mov rax, [rdi]",
    "dec esi",
    "jnz 2b",
    "syscall",
    ".globl case_end", "case_end:",
    traps = sym TRAPS,
    interrupt = sym interrupt,
);

unsafe extern "C" {
    static case_fault: [u8; 0];
    static case_call: [u8; 0];
    #[link_name = "case_interrupt_0xe1"]
    static case_request: [u8; 0];
    #[link_name = "case_interrupt_0xe2"]
    static case_timer: [u8; 0];
    #[link_name = "case_interrupt_0xe3"]
    static case_look: [u8; 0];
    static case_calls: [u8; 0];
    static case_loads: [u8; 0];
    static case_end: [u8; 0];
}

extern "C" fn interrupt(vector: u32) {
    let taken = &me().taken[vector as usize - 0xe0];
    taken.fetch_add(1, SeqCst);
    if vector == u32::from(apic::LOOK) {
        invlpg(place(LOADED));
        DROPPED.fetch_add(1, SeqCst);
    }
    apic::end();
}

/// Has the case's handlers take what this vCPU gets from now on. All else still crashes as before.
fn take_over() {
    static GATES: [[AtomicU64; 2]; 256] = [const { [const { AtomicU64::new(0) }; 2] }; 256];
    if number() == 0 {
        let mut old = Pointer { limit: 0, base: 0 };
        // SAFETY: it only writes there.
        unsafe { asm!("sidt [{}]", in(reg) &raw mut old, options(nostack, preserves_flags)) };
        let old = old.base as *const [u64; 2];
        for (n, gate) in GATES.iter().enumerate() {
            // SAFETY: the monitor's gates are as many, and nobody writes them any more.
            let mut words = unsafe { old.wrapping_add(n).read() };
            let handler = match n {
                14 => &raw const case_fault,
                0xe1 => &raw const case_request,
                0xe2 => &raw const case_timer,
                0xe3 => &raw const case_look,
                _ => ptr::null(),
            } as u64;
            if handler != 0 {
                // Its stack stays.
                let rest = words[0] & 0x0000_ffff_0000_0000 | u64::from(KERNEL_CODE) << 16;
                words = [
                    rest | handler & 0xffff | (handler >> 16 & 0xffff) << 48,
                    handler >> 32,
                ];
            }
            for (to, word) in gate.iter().zip(words) {
                to.store(word, SeqCst);
            }
        }
    }
    meet();
    let new = Pointer {
        limit: 4095,
        base: GATES.as_ptr() as u64,
    };
    // SAFETY: the gates are static, and the first vCPU has filled them.
    unsafe {
        asm!("lidt [{}]", in(reg) &raw const new, options(readonly, nostack, preserves_flags))
    };
}

/// Runs ring 3's code, `times` times.
fn program(code: *const [u8; 0], times: u32, address: u64) {
    let at = place(CODE) + (code as u64 - &raw const case_calls as u64);
    // SAFETY: the code changes these registers alone, and the handler of its last call comes back here, in ring 0 and with
    // the stack as it is. Interrupts stay off.
    unsafe {
        asm!("lea r12, [rip + 2f]", "sysretq", "2:", inout("rcx") at => _, inout("r11") 2u64 => _, out("r12") _,
            inout("esi") times => _, inout("rdi") address => _, out("rax") _)
    };
}

/// A part whose `each` takes so many calls and faults.
fn traps(name: &str, times: u64, mut each: impl FnMut()) {
    measure(name, times, || {
        let before = TRAPS.load(SeqCst);
        each();
        if TRAPS.load(SeqCst) - before != times {
            log::crash(format_args!("{name}: not {times} traps"));
        }
    });
}

fn load(at: u64) {
    // SAFETY: the page is there, or else the handler goes on behind the load. It has 3 bytes.
    unsafe { asm!("mov rax, [rdi]", in("rdi") at, out("rax") _, options(nostack, readonly)) };
}

/// The entry of a page of the case.
fn leaf(page: u64) -> *mut u64 {
    let mut table = x86::read_cr3() & ADDRESS;
    for level in (2..=4).rev() {
        // SAFETY: the monitor's own tables, which `map` has made for this address.
        table = unsafe { entry(table, place(page), level).read() } & ADDRESS;
    }
    entry(table, place(page), 1)
}

/// 20 interrupts, each taken by the vCPU before the next.
fn interrupts(other: &PerCpu) {
    let taken = &other.taken[usize::from(apic::REQUEST) - 0xe0];
    for _ in 0..20 {
        let before = taken.load(SeqCst);
        apic::send(other.number, apic::REQUEST);
        while taken.load(SeqCst) == before {
            spin_loop();
        }
    }
}

pub(super) fn events(number: u32) -> ! {
    static AREAS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    static TOLD: AtomicU64 = AtomicU64::new(0);
    static OVER: AtomicU64 = AtomicU64::new(0);
    AREAS[number as usize].store(ptr::from_ref(me()) as u64, SeqCst);
    take_over();
    if number > 0 {
        while TOLD.load(SeqCst) < u64::from(number) {
            spin_loop();
        }
        // SAFETY: the handlers keep every register, and have stacks of their own.
        unsafe { asm!("sti") };
        READERS.fetch_add(1, SeqCst);
        while OVER.load(SeqCst) == 0 {
            load(place(LOADED));
        }
        // SAFETY: as it was.
        unsafe { asm!("cli") };
        end(number)
    }

    let root = x86::read_cr3();
    let frames = [heap::zeroed(0), heap::zeroed(0), heap::zeroed(0)];
    let [Some(code), Some(data), Some(second)] = frames else {
        log::crash(format_args!("no memory"))
    };
    let len = &raw const case_end as usize - &raw const case_calls as usize;
    // SAFETY: a frame of ours, longer than this code.
    unsafe {
        ptr::copy_nonoverlapping((&raw const case_calls).cast::<u8>(), heap::reach(code), len)
    };
    for (page, frame, bits) in [
        (LOADED, data, DATA & !GLOBAL),
        (CODE, code, USER_TEXT & !GLOBAL),
    ] {
        // SAFETY: nothing else is there, and the other vCPUs wait.
        let done = unsafe { map(root & ADDRESS, place(page), frame, PAGE, bits) };
        if let Err(error) = done {
            log::crash(format_args!("no page for the case: {error:?}"));
        }
    }
    // SAFETY: a table of ours, and a frame of ours.
    unsafe {
        ptr::copy_nonoverlapping(
            heap::reach(root & ADDRESS),
            heap::reach(second),
            PAGE as usize,
        )
    };

    // SAFETY: the register takes any address in this half, and is put back below.
    let call = unsafe { x86::rdmsr(x86::MSR_LSTAR) };
    // SAFETY: as above.
    unsafe { x86::wrmsr(x86::MSR_LSTAR, &raw const case_call as u64) };
    // One more goes back out of ring 3.
    traps("a call and back", 1_001, || {
        program(&raw const case_calls, 1_001, 0);
    });
    traps("a program's fault and back", 101, || {
        program(&raw const case_loads, 100, place(NOTHING));
    });
    traps("the kernel's fault and back", 100, || {
        (0..100).for_each(|_| load(place(NOTHING)));
    });
    let memory = caches();
    let cold = |name, once: &dyn Fn()| {
        sample(name, 1, || {
            read(memory, CACHES);
            let since = now();
            once();
            now() - since
        });
    };
    cold("nothing, cold", &|| {});
    cold("a program's load and call, cold", &|| {
        program(&raw const case_loads, 1, place(LOADED));
    });
    cold("a program's fault and call, cold", &|| {
        program(&raw const case_loads, 1, place(NOTHING));
    });
    cold("the kernel's fault and back, cold", &|| {
        load(place(NOTHING));
    });
    // SAFETY: what it was.
    unsafe { x86::wrmsr(x86::MSR_LSTAR, call) };

    // SAFETY: the handlers keep every register, and have stacks of their own.
    unsafe { asm!("sti") };
    measure("an interrupt to itself, taken and ended", 20, || {
        interrupts(me());
    });
    let flags = window(start::boot().guest_physical(FLAGS)).cast::<u32>();
    measure("a read of a device", 10, || {
        for _ in 0..10 {
            // SAFETY: a register of the VMM's serial port, whose read changes nothing.
            unsafe { flags.read_volatile() };
        }
    });

    // Each has a number, by which the CPU keeps its translations.
    const KEEP: u64 = 1 << 63;
    let tagged = x86::read_cr4() & x86::CR4_PCIDE != 0;
    let of = |table: u64, tag: u64| table | if tagged { KEEP | tag } else { 0 };
    let roots = [of(root & ADDRESS, 0x701), of(second, 0x702)];
    measure("other tables, and a load by them", 100, || {
        for n in 0..100 {
            // SAFETY: both map the same.
            unsafe { x86::write_cr3(roots[n % 2]) };
            load(place(LOADED));
        }
    });
    // SAFETY: what it was.
    unsafe { x86::write_cr3(root) };

    let place_of = leaf(LOADED);
    let changes = |name| {
        let others = READERS.load(SeqCst);
        measure(name, 50, || {
            for n in 0..50 {
                // The software's bits, which change nothing.
                // SAFETY: the entry of a page that is there all the time.
                unsafe { place_of.write_volatile(data | DATA & !GLOBAL | (n & 1) << 9) };
                DROPPED.store(0, SeqCst);
                if others != 0 {
                    apic::send_set((2 << others) - 2, apic::LOOK);
                }
                invlpg(place(LOADED));
                while DROPPED.load(SeqCst) != others {
                    spin_loop();
                }
                load(place(LOADED));
            }
        });
    };
    let with = |readers| {
        TOLD.store(readers, SeqCst);
        while READERS.load(SeqCst) < readers {
            spin_loop();
        }
    };
    changes("a page's TLBI and a load there, nobody else at it");
    with(1);
    changes("the same, 1 other at it");
    // SAFETY: that vCPU has put its area there, which stays.
    let other = unsafe { &*(AREAS[1].load(SeqCst) as *const PerCpu) };
    measure("an interrupt to another vCPU, until taken", 20, || {
        interrupts(other);
    });
    with(3);
    changes("the same, 3 others at it");
    OVER.store(1, SeqCst);
    // SAFETY: as it was.
    unsafe { asm!("cli") };
    end(number)
}
