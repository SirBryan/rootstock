//! The two timers of a vCPU: when each fires, its interrupt, and code that is interrupted.
//!
//! **Choices.** What a timer that is off says of its deadline is up to the machine and only
//! remarked. Apple's interrupt controller does not show the virtual timer in its pending register,
//! against the specification, so only the physical one's bit is told. No duration is told, as a machine may be late, but none may be early.
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cpu::{Frame, enter, hook, user};
use crate::gic::{self, NONE, PHYSICAL, VIRTUAL};

/// Ticks of 24 MHz: some 0.4 ms.
const SOON: u64 = 10_000;

macro_rules! timer {
    ($name:ident, $count:literal, $control:literal, $deadline:literal, $left:literal) => {
        mod $name {
            use core::arch::asm;

            pub(super) fn now() -> u64 {
                // SAFETY: only waits, so that the counter is read here and not earlier.
                unsafe { asm!("isb") };
                read!($count)
            }
            /// ENABLE 1, IMASK 2, ISTATUS 4.
            pub(super) fn control() -> u64 {
                // SAFETY: as above.
                unsafe { asm!("isb") };
                read!($control)
            }
            pub(super) fn set_control(value: u64) {
                set!($control, value);
            }
            pub(super) fn deadline() -> u64 {
                read!($deadline)
            }
            pub(super) fn set_deadline(value: u64) {
                set!($deadline, value);
            }
            pub(super) fn left() -> i64 {
                read!($left) as u32 as i32 as i64
            }
            pub(super) fn set_left(value: u32) {
                set!($left, u64::from(value));
            }
        }
    };
}
timer!(
    virt,
    "cntvct_el0",
    "cntv_ctl_el0",
    "cntv_cval_el0",
    "cntv_tval_el0"
);
timer!(
    phys,
    "cntpct_el0",
    "cntp_ctl_el0",
    "cntp_cval_el0",
    "cntp_tval_el0"
);

pub(crate) fn run() {
    say!("cntfrq_el0: {}", read!("cntfrq_el0"));
    let first = virt::now();
    let backwards = (0..10_000).fold((first, 0), |(last, bad), _| {
        let now = virt::now();
        (now, bad + u64::from(now < last))
    });
    say!("the counter went backwards {} times", backwards.1);
    macro_rules! each {
        ($name:literal, $timer:ident) => {{
            use $timer::*;
            say!("{}:", $name);
            for on in [0, 1] {
                for mask in [0, 2] {
                    set_deadline(now() + 1_000_000_000);
                    set_control(on | mask);
                    let before = control();
                    let at = now() + SOON;
                    set_deadline(at);
                    while now() < at {}
                    let after = control();
                    let remark = if on == 0 { "# " } else { "" };
                    say!("{remark}  enable {on} imask {}: {before} before the deadline, {after} behind it", mask / 2);
                }
            }
            set_control(3);
            set_left(100_000_000);
            let (at, now_) = (deadline(), now());
            say!("  tval sets the deadline from now: {}", at > now_ && at - now_ <= 100_000_000);
            say!("  and reads what is left: {}, status {}", (1..=100_000_000).contains(&left()), control());
            set_left(-1000_i32 as u32);
            say!("  a negative one is over: {}, status {}", (now() - deadline()) >= 1000, control());
            say!("  and reads negative: {}", left() <= -1000);
            set_deadline(0);
            say!("  deadline 0: status {}", control());
            set_deadline(u64::MAX);
            say!("  the last deadline: status {}", control());
            set_control(0);
        }};
    }
    each!("virtual", virt);
    each!("physical", phys);

    gic::start();
    gic::join();
    pending();
    waits();
    put_off();
    over_at_once();
    interrupted();
    set!("cntv_ctl_el0", 0);
    hook(None);
}

/// The interrupt as the controller sees it, while it is not let in.
fn pending() {
    for (name, interrupt) in [("virtual", VIRTUAL), ("physical", PHYSICAL)] {
        gic::mark(gic::ENABLE, interrupt);
        let set = |control: u64| match interrupt {
            VIRTUAL => virt::set_control(control),
            _ => phys::set_control(control),
        };
        say!("{name} at first: {:?}", gic::waiting());
        match interrupt {
            VIRTUAL => virt::set_deadline(0),
            _ => phys::set_deadline(0),
        }
        set(3);
        settle();
        say!("  over and masked: {:?}", gic::waiting());
        set(1);
        while gic::waiting().0 == 0 {}
        say!("  over: {:?}", gic::waiting());
        if interrupt == PHYSICAL {
            say!("  pending {}", gic::bit(gic::PEND, interrupt));
        }
        let taken = gic::acknowledge();
        say!("  acknowledged {taken}, then {}", gic::acknowledge());
        set(0);
        settle();
        gic::end(taken);
        settle();
        say!("  off and ended: {:?}", gic::waiting());
        set(1);
        while gic::waiting().0 == 0 {}
        // The line goes down before anybody has acknowledged it.
        set(0);
        settle();
        say!(
            "  gone again: {:?}, {}",
            gic::waiting(),
            gic::acknowledge() == NONE
        );
    }
}

/// Gives the interrupt controller a moment for a line that has moved.
fn settle() {
    let start = virt::now();
    while virt::now() - start < 2400 {}
}

/// What the handler has seen: how many interrupts, the last one's number, and the vector.
static COUNT: AtomicU64 = AtomicU64::new(0);
static LAST: AtomicU64 = AtomicU64::new(0);
static VECTOR: AtomicU64 = AtomicU64::new(0);
/// Ticks to the next interrupt; 0 switches the timer off.
static AGAIN: AtomicU64 = AtomicU64::new(0);

fn tick(frame: &mut Frame) {
    let interrupt = gic::acknowledge();
    LAST.store(interrupt, SeqCst);
    VECTOR.store(frame.vector, SeqCst);
    COUNT.store(COUNT.load(SeqCst) + 1, SeqCst);
    next();
    if interrupt < NONE {
        gic::end(interrupt);
    }
}

fn next() {
    let again = AGAIN.load(SeqCst);
    virt::set_deadline(virt::now() + again);
    virt::set_control(u64::from(again != 0));
}

/// Sleeps until the interrupt is there.
fn waits() {
    hook(Some(tick));
    COUNT.store(0, SeqCst);
    let start = virt::now();
    virt::set_deadline(start + SOON);
    virt::set_control(1);
    // With interrupts masked `wfi` ends as well.
    while gic::waiting().0 == 0 {
        // SAFETY: only waits.
        unsafe { asm!("wfi") };
    }
    let early = virt::now() < start + SOON;
    say!(
        "wfi, masked: count {}, too early {early}",
        COUNT.load(SeqCst)
    );
    gic::open();
    say!(
        "  let in: count {} interrupt {} vector {:x}",
        COUNT.load(SeqCst),
        LAST.load(SeqCst),
        VECTOR.load(SeqCst)
    );
    AGAIN.store(SOON, SeqCst);
    let start = virt::now();
    next();
    while COUNT.load(SeqCst) < 21 {
        // SAFETY: the handler keeps all registers. The interrupt may come before `wfi`, so another
        // look at the count comes behind it either way: the next interrupt is on its way by then.
        unsafe { asm!("msr daifclr, #3", "wfi", "msr daifset, #3") };
    }
    AGAIN.store(0, SeqCst);
    next();
    say!("20 ticks, too early {}", virt::now() - start < 20 * SOON);
    // EVNTEN, and EVNTI 12: the counter itself wakes `wfe`, some 3000 times a second.
    let before = read!("cntkctl_el1");
    set!("cntkctl_el1", 1 << 2 | 12 << 4);
    let start = virt::now();
    while virt::now() - start < 20 * SOON {
        // SAFETY: only waits.
        unsafe { asm!("wfe") };
    }
    set!("cntkctl_el1", before);
    say!("wfe with an event stream ends");
}

/// A deadline that is written when it is over already, with interrupts masked: the timer says so at once, and one interrupt comes
/// when they are let in. Before that it was far away, or the interrupt waited already.
fn over_at_once() {
    const FAR: u64 = 1_000_000_000;
    hook(Some(tick));
    AGAIN.store(0, SeqCst);
    for (name, ahead) in [("far away", FAR), ("over before", 0)] {
        let (mut told, mut before, mut came) = (0, 0, 0);
        for _ in 0..50 {
            COUNT.store(0, SeqCst);
            virt::set_deadline(virt::now() + ahead);
            virt::set_control(1);
            if ahead == 0 {
                settle();
            }
            virt::set_left(-1000_i32 as u32);
            told += u64::from(virt::control() == 5);
            before += COUNT.load(SeqCst);
            gic::open();
            settle();
            // One that had not reached this vCPU yet.
            gic::open();
            came += COUNT.load(SeqCst);
        }
        say!(
            "{name}, then over: told {told} times, {before} came masked, {came} let in, the last {}",
            LAST.load(SeqCst)
        );
    }
}

/// A deadline that is moved to later before it comes, or whose timer is switched off then: no interrupt comes at the
/// first one, neither to code that runs nor to a `wfi`.
fn put_off() {
    const FIRST: u64 = 2400;
    hook(Some(tick));
    AGAIN.store(0, SeqCst);
    for (name, on, sleeps) in [
        ("put off", true, false),
        ("put off, in wfi", true, true),
        ("switched off", false, false),
    ] {
        let (mut early, mut came, mut rounds) = (0, 0, 0);
        while rounds < 50 {
            COUNT.store(0, SeqCst);
            let first = virt::now() + FIRST;
            virt::set_deadline(first);
            virt::set_control(1);
            let at = first + SOON;
            if on {
                virt::set_deadline(at);
            } else {
                virt::set_control(0);
            }
            // The machine may have been held up in between, and the first one have come.
            if virt::now() >= first {
                virt::set_control(0);
                settle();
                continue;
            }
            rounds += 1;
            loop {
                gic::open();
                let (count, now) = (COUNT.load(SeqCst), virt::now());
                if now >= at && (count != 0 || !on) {
                    break;
                }
                early += u64::from(count != 0 && now < at);
                if sleeps && count == 0 {
                    // SAFETY: only waits: interrupts are masked, so one that has come since ends it at once.
                    unsafe { asm!("wfi") };
                }
            }
            came += COUNT.load(SeqCst);
        }
        say!("{name}: {early} early, {came} interrupts of {rounds}");
    }
}

/// Loops that know nothing of the interrupts that stop them, at both levels.
fn interrupted() {
    COUNT.store(0, SeqCst);
    // At EL1, ended by the handler alone.
    fn leave(frame: &mut Frame) {
        let last = COUNT.load(SeqCst) == 49;
        if last {
            // Another could come before the loop's end masks it again.
            AGAIN.store(0, SeqCst);
        }
        tick(frame);
        if last {
            frame.elr = frame.x[30];
        }
    }
    hook(Some(leave));
    AGAIN.store(1000, SeqCst);
    next();
    // SAFETY: the handler keeps all registers and ends the endless loop.
    unsafe {
        asm!("adr x30, 3f", "msr daifclr, #3", "2: b 2b", "3: msr daifset, #3", out("x30") _)
    };
    say!("an endless loop at el1: {} interrupts", COUNT.load(SeqCst));

    COUNT.store(0, SeqCst);
    AGAIN.store(1000, SeqCst);
    next();
    // The call is one by which macOS sets a key. Whether there is one is up to the firmware, but not that it
    // comes back, nor that it lets the interrupts in.
    // SAFETY: the handler keeps all other registers and ends the endless loop.
    unsafe {
        asm!("adr x30, 3f", "msr daifclr, #3", "2: mov w0, #3", "movk w0, #0xc100, lsl #16", "hvc #0", "b 2b",
            "3: msr daifset, #3", out("x30") _, clobber_abi("C"))
    };
    say!(
        "an endless loop of calls at el1: {} interrupts",
        COUNT.load(SeqCst)
    );

    COUNT.store(0, SeqCst);
    AGAIN.store(1000, SeqCst);
    hook(Some(tick));
    next();
    let (mut a, mut b, mut c, mut rounds) = (0_u64, 1_u64, 0_u64, 0_u64);
    // Until enough interrupts have come, in whole rounds of known length.
    while COUNT.load(SeqCst) < 200 {
        // SAFETY: the handler keeps all registers. The flags live over the interrupts too.
        unsafe {
            asm!("msr daifclr, #3", "mov {n}, #10000", "2:", "add {a}, {a}, {b}", "eor {c}, {c}, {a}",
                "ror {c}, {c}, #7", "adds {b}, {b}, #2", "adc {c}, {c}, xzr", "sub {n}, {n}, #1", "cbnz {n}, 2b",
                "msr daifset, #3", n = out(reg) _, a = inout(reg) a, b = inout(reg) b, c = inout(reg) c)
        };
        rounds += 1;
    }
    AGAIN.store(0, SeqCst);
    next();
    let n = rounds * 10_000;
    // The sum of the first odd numbers is a square. The third is worked out again undisturbed.
    let (mut x, mut y, mut z) = (0_u64, 1_u64, 0_u64);
    for _ in 0..n {
        x = x.wrapping_add(y);
        z = (z ^ x).rotate_right(7);
        y += 2;
    }
    say!(
        "a loop at el1: {} {} {}",
        a == n.wrapping_mul(n),
        b == 2 * n + 1,
        c == z
    );

    // At EL0 each interrupt comes out of `enter`.
    let at = el0_code!(
        "2: add x1, x1, #1",
        "add x2, x2, x1",
        "cmp x1, x3",
        "b.ne 2b"
    );
    let mut frame = user(at, 0, 0);
    let end = 20_000_000;
    frame.x[3] = end;
    frame.spsr = 0;
    let (mut count, mut strange) = (0, 0);
    loop {
        // Each time a little later, so that the interrupts fall everywhere in the loop.
        virt::set_deadline(virt::now() + 1000 + count % 97);
        virt::set_control(1);
        enter(&mut frame);
        virt::set_control(0);
        if frame.vector != 0x480 {
            break;
        }
        count += 1;
        strange += u64::from(frame.elr < at || frame.elr > at + 16);
        let interrupt = gic::acknowledge();
        if interrupt < NONE {
            gic::end(interrupt);
        }
    }
    say!(
        "a loop at el0: esr {:x}, {} {}",
        frame.esr,
        frame.x[1] == end,
        frame.x[2] == end * (end + 1) / 2
    );
    say!(
        "  interrupted often enough {}, elsewhere {strange}",
        count > 20
    );
}
