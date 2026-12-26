//! The interrupt controller: SGIs, priorities and preemption, both ways to end an interrupt, groups,
//! shared interrupts, and their sending from one vCPU to others.
//!
//! **Choices.** Interrupts of equal priority come in an order of the machine's, so none are equal
//! here. Priorities have 5 bits or more, and only 3 are used. What the registers say of the machine
//! itself is remarked.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};

use crate::cpu::{Frame, hook};
use crate::gic::{
    self, ACTIVATE, CONFIGURE, DISABLE, ENABLE, GROUP, NONE, PEND, PRIORITY, UNPEND, acknowledge,
    deactivate, end, frame, get, mark, put, send, set_priority, waiting,
};

/// A shared interrupt that nothing in the machine uses, and another.
const SHARED: u64 = 40;
const OTHER: u64 = 75;

macro_rules! mask_priority {
    ($value:expr) => {
        set!("s3_0_c4_c6_0", $value)
    };
}
fn running() -> u64 {
    read!("s3_0_c12_c11_3")
}
fn most_urgent() -> u64 {
    read!("s3_0_c12_c12_2")
}

/// Waits until an interrupt sent to this vCPU itself is there. The programs send with interrupts
/// masked.
fn arrives() {
    while waiting() == (0, 0) {
        spin_loop();
    }
}

pub(crate) fn one() {
    gic::start();
    gic::join();
    say!(
        "# distributor {:08x} {:08x}, iidr {:08x}",
        get(bare::GICD),
        get(bare::GICD + 4),
        get(bare::GICD + 8)
    );
    say!(
        "# icc_ctlr {:x} icc_sre {:x}",
        read!("s3_0_c12_c12_4"),
        read!("s3_0_c12_c12_5")
    );
    say!(
        "at first: {:?} iar {} hppir {} rpr {:x}",
        waiting(),
        acknowledge(),
        most_urgent(),
        running()
    );
    registers();
    order();
    preemption();
    split_end();
    disabled();
    active();
    shared();
    vectors();
    group_0();
}

/// The bits that an interrupt has in memory.
fn registers() {
    for interrupt in [5, 27, SHARED, OTHER] {
        if interrupt >= 32 {
            mark(GROUP, interrupt);
        }
        let base = frame(interrupt);
        set_priority(interrupt, 0xe0);
        let high = get(base + PRIORITY + interrupt / 4 * 4) >> (interrupt % 4 * 8) & 0xe0;
        set_priority(interrupt, 0x60);
        let low = get(base + PRIORITY + interrupt / 4 * 4) >> (interrupt % 4 * 8) & 0xe0;
        say!("interrupt {interrupt}: priority {high:x} {low:x}");
        for on in [true, false] {
            mark(if on { ENABLE } else { DISABLE }, interrupt);
            say!(
                "  enabled {} {}",
                gic::bit(ENABLE, interrupt),
                gic::bit(DISABLE, interrupt)
            );
        }
        mark(PEND, interrupt);
        let pending = (gic::bit(PEND, interrupt), gic::bit(UNPEND, interrupt));
        mark(UNPEND, interrupt);
        say!("  pending {pending:?}, then {}", gic::bit(PEND, interrupt));
        mark(ACTIVATE, interrupt);
        let active = gic::bit(ACTIVATE, interrupt);
        mark(ACTIVATE + 0x80, interrupt);
        say!("  active {active}, then {}", gic::bit(ACTIVATE, interrupt));
    }
    // Edges for ever, by the specification; Apple's controller says 0.
    say!(
        "# configuration of the sgis: {:x}",
        get(frame(0) + CONFIGURE)
    );
    let words = frame(SHARED) + CONFIGURE + SHARED / 16 * 4;
    let shift = SHARED % 16 * 2;
    for edge in [2, 0] {
        put(words, get(words) & !(3 << shift) | edge << shift);
        say!("configuration of {SHARED}: {:x}", get(words) >> shift & 3);
    }
    gic::route(SHARED, 0);
    mark(ENABLE, 5);
}

/// The most urgent one first, and what a mask holds back.
fn order() {
    for (interrupt, priority) in [(1, 0xc0), (2, 0x40), (3, 0x80), (4, 0x20)] {
        set_priority(interrupt, priority);
        send(interrupt, 1);
    }
    while (1..5).any(|interrupt| !gic::bit(PEND, interrupt)) {
        spin_loop();
    }
    mask_priority!(0x80);
    say!("sent 1 at c0, 2 at 40, 3 at 80, 4 at 20; the mask at 80");
    for _ in 0..3 {
        let (waits, urgent) = (waiting(), most_urgent());
        let taken = acknowledge();
        say!(
            "  {waits:?} hppir {urgent}, iar {taken}, rpr {:x}",
            running()
        );
        if taken < NONE {
            end(taken);
        }
    }
    mask_priority!(0xff);
    for _ in 0..3 {
        let taken = acknowledge();
        say!("  without it: iar {taken}, rpr {:x}", running());
        if taken < NONE {
            end(taken);
        }
    }
}

/// While one is served, only a more urgent one gets through, and only as the binary point allows.
fn preemption() {
    for (interrupt, priority) in [(1, 0x60), (2, 0x80), (3, 0x40)] {
        set_priority(interrupt, priority);
    }
    send(1, 1);
    arrives();
    let first = acknowledge();
    send(2, 1);
    while !gic::bit(PEND, 2) {
        spin_loop();
    }
    say!(
        "{first} runs at {:x}; 2 at 80 waits: {:?} hppir {} iar {}",
        running(),
        waiting(),
        most_urgent(),
        acknowledge()
    );
    send(3, 1);
    arrives();
    let second = acknowledge();
    say!("  {second} at 40 goes before: rpr {:x}", running());
    end(second);
    say!("  ended: rpr {:x} {:?}", running(), waiting());
    end(first);
    say!("  ended: rpr {:x} {:?} iar {}", running(), waiting(), {
        let third = acknowledge();
        end(third);
        third
    });
    // With 7, no bit of the priority counts for preemption but the lowest groups' own.
    for point in [5, 6, 7] {
        set!("s3_0_c12_c12_3", point);
        send(1, 1);
        arrives();
        let first = acknowledge();
        send(3, 1);
        while !gic::bit(PEND, 3) {
            spin_loop();
        }
        let gets_through = waiting();
        say!(
            "binary point {}: 40 before 60 {gets_through:?}",
            read!("s3_0_c12_c12_3")
        );
        // The architecture gives the group priority, without the bits that the binary point takes away.
        // Apple's GIC, which is software, gives all of it.
        say!("#   rpr {:x}", running());
        end(first);
        let second = acknowledge();
        end(second);
        say!("  then {second}");
    }
    set!("s3_0_c12_c12_3", 0);
}

/// EOImode 1: the priority is given up first, the interrupt later.
fn split_end() {
    set!("s3_0_c12_c12_4", 2);
    for interrupt in [1, 2] {
        set_priority(interrupt, 0x60);
    }
    send(1, 1);
    arrives();
    let first = acknowledge();
    end(first);
    say!(
        "split: {first} dropped, rpr {:x}, active {}",
        running(),
        gic::bit(ACTIVATE, 1)
    );
    send(1, 1);
    while !gic::bit(PEND, 1) {
        spin_loop();
    }
    say!("  sent again: {:?} iar {}", waiting(), acknowledge());
    send(2, 1);
    arrives();
    let second = acknowledge();
    end(second);
    deactivate(second);
    say!("  another of the same priority: {second}");
    deactivate(first);
    arrives();
    let again = acknowledge();
    say!("  ended: active {}, iar {again}", gic::bit(ACTIVATE, 1));
    end(again);
    deactivate(again);
    set!("s3_0_c12_c12_4", 0);
    say!(
        "  at the end: active {}, {:?}",
        gic::bit(ACTIVATE, 1),
        waiting()
    );
}

/// What is off waits, and comes when it is switched on.
fn disabled() {
    mark(DISABLE, 1);
    send(1, 1);
    while !gic::bit(PEND, 1) {
        spin_loop();
    }
    say!("off: {:?} iar {}", waiting(), acknowledge());
    mark(ENABLE, 1);
    arrives();
    say!("  on: {:?}", waiting());
    set!("s3_0_c12_c12_7", 0);
    say!("  its group off: {:?}", waiting());
    set!("s3_0_c12_c12_7", 1);
    arrives();
    mark(DISABLE, 1);
    while waiting() != (0, 0) {
        spin_loop();
    }
    say!("  off again: iar {}", acknowledge());
    mark(UNPEND, 1);
    mark(ENABLE, 1);
    say!("  taken back: {:?} iar {}", waiting(), acknowledge());
}

/// Sent again while it is served.
fn active() {
    send(1, 1);
    arrives();
    let first = acknowledge();
    let one = (gic::bit(PEND, 1), gic::bit(ACTIVATE, 1));
    send(1, 1);
    while !gic::bit(PEND, 1) {
        spin_loop();
    }
    say!(
        "served: pending and active {one:?}, sent again {:?}",
        (gic::bit(PEND, 1), gic::bit(ACTIVATE, 1))
    );
    end(first);
    arrives();
    let again = acknowledge();
    end(again);
    say!("  comes again: {again}, then {}", acknowledge());
}

/// A shared interrupt, made pending by its register.
fn shared() {
    let words = frame(SHARED) + CONFIGURE + SHARED / 16 * 4;
    for edge in [2, 0] {
        put(
            words,
            get(words) & !(3 << (SHARED % 16 * 2)) | edge << (SHARED % 16 * 2),
        );
        set_priority(SHARED, 0x60);
        mark(ENABLE, SHARED);
        mark(PEND, SHARED);
        arrives();
        let taken = acknowledge();
        let state = (gic::bit(PEND, SHARED), gic::bit(ACTIVATE, SHARED));
        end(taken);
        say!(
            "shared, configured {edge}: {taken} {state:?}, then {:?} {}",
            waiting(),
            acknowledge()
        );
        mark(PEND, SHARED);
        arrives();
        mark(UNPEND, SHARED);
        while waiting() != (0, 0) {
            spin_loop();
        }
        say!("  taken back: {}", acknowledge());
        mark(DISABLE, SHARED);
    }
}

/// How often the handler was entered, and how deep.
static DEPTH: AtomicU64 = AtomicU64::new(0);

/// Handlers that let more urgent interrupts in.
fn vectors() {
    fn serve(frame: &mut Frame) {
        let taken = acknowledge();
        let depth = DEPTH.load(SeqCst) + 1;
        DEPTH.store(depth, SeqCst);
        say!(
            "  depth {depth}: {taken}, vector {:x} spsr {:x}, rpr {:x}",
            frame.vector,
            frame.spsr & 0x3df,
            running()
        );
        // Each sends the next more urgent one, up to 3.
        if taken < 3 {
            send(taken + 1, 1);
            arrives();
            gic::open();
        }
        end(taken);
        DEPTH.store(depth - 1, SeqCst);
    }
    for (interrupt, priority) in [(1, 0x80), (2, 0x60), (3, 0x40)] {
        set_priority(interrupt, priority);
    }
    hook(Some(serve));
    say!("handlers inside handlers:");
    send(1, 1);
    arrives();
    gic::open();
    // At once, as soon as they are let in.
    send(3, 1);
    arrives();
    // SAFETY: the handler keeps all registers.
    unsafe { asm!("msr daif, xzr", "msr daifset, #3") };
    say!(
        "  back at depth {}, rpr {:x}",
        DEPTH.load(SeqCst),
        running()
    );
    hook(None);
}

/// Group 0 comes as an FIQ and has its own registers.
fn group_0() {
    put(frame(0) + GROUP, !(1 << 6));
    set!("s3_0_c12_c12_6", 1); // ICC_IGRPEN0_EL1
    set_priority(6, 0x60);
    set!("s3_0_c12_c11_7", 6 << 24 | 1); // ICC_SGI0R_EL1
    arrives();
    let other = acknowledge();
    let taken = read!("s3_0_c12_c8_0"); // ICC_IAR0_EL1
    say!("group 0: iar1 {other}, iar0 {taken}, rpr {:x}", running());
    set!("s3_0_c12_c8_1", taken); // ICC_EOIR0_EL1
    say!("  ended: {:?} rpr {:x}", waiting(), running());
    put(frame(0) + GROUP, u32::MAX);
}

const CPUS: u64 = 4;
/// How many interrupts each vCPU has served, and the last one.
static SERVED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static LAST: [AtomicU64; 4] = [const { AtomicU64::new(NONE) }; 4];
static READY: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];

fn count(frame: &mut Frame) {
    let own = crate::start::number();
    let taken = acknowledge();
    if frame.vector != 0x280 || taken >= NONE {
        return;
    }
    LAST[own].store(taken, SeqCst);
    end(taken);
    // A chain: each hands it to the next.
    if taken == 9 && own as u64 + 1 < CPUS {
        send(9, 2 << own);
    }
    SERVED[own].store(SERVED[own].load(SeqCst) + 1, SeqCst);
}

fn served() -> [u64; 4] {
    [0, 1, 2, 3].map(|cpu: usize| SERVED[cpu].load(SeqCst))
}

/// Waits until the vCPUs have served so many, with this one's interrupts let in.
fn until(want: [u64; 4]) {
    while served() != want {
        gic::open();
    }
}

pub(crate) fn several() {
    gic::start();
    gic::join();
    for cpu in 1..CPUS {
        crate::psci::start(cpu);
    }
    READY[0].store(true, SeqCst);
    while READY.iter().any(|ready| !ready.load(SeqCst)) {
        spin_loop();
    }
    hook(Some(count));
    for (to, want) in [
        (0b0010, [0, 1, 0, 0]),
        (0b1100, [0, 1, 1, 1]),
        (0b1111, [1, 2, 2, 2]),
    ] {
        send(8, to);
        until(want);
        say!("sent to {to:04b}: {:?}", served());
    }
    gic::send_others(8);
    until([1, 3, 3, 3]);
    say!("sent to all others: {:?}", served());
    for n in 0..1000 {
        send(9, 1);
        until([2 + n, 4 + n, 4 + n, 4 + n]);
    }
    say!("a chain, 1000 times: {:?}", served());
    // One after the other, without an answer: as many or fewer arrive, but the last one does.
    for cpu in 0..CPUS {
        mark(GROUP, SHARED);
        set_priority(SHARED, 0x60);
        let words = frame(SHARED) + CONFIGURE + SHARED / 16 * 4;
        put(words, get(words) | 2 << (SHARED % 16 * 2));
        gic::route(SHARED, cpu);
        mark(ENABLE, SHARED);
        let before = SERVED[cpu as usize].load(SeqCst);
        mark(PEND, SHARED);
        while SERVED[cpu as usize].load(SeqCst) == before {
            gic::open();
        }
        say!(
            "a shared one for vCPU {cpu}: {} there, {:?}",
            LAST[cpu as usize].load(SeqCst),
            served()
        );
    }
}

/// Each other vCPU sleeps until an interrupt comes, for ever.
pub(crate) fn other(number: usize) -> ! {
    gic::join();
    hook(Some(count));
    READY[number].store(true, SeqCst);
    loop {
        // SAFETY: the handler keeps all registers. An interrupt that comes before `wfi` is served
        // there, and the next one ends it.
        unsafe { asm!("wfi", "msr daifclr, #3", "isb", "msr daifset, #3") };
    }
}
