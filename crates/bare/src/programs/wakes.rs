//! vCPUs that wait for one another's interrupts, where one that got lost stops the program for good.
//!
//! A token goes from vCPU to vCPU. Who has none waits for an interrupt, in one of the ways of an operating system:
//! asleep, in a loop of the kernel or of a program, or at a lock. Nothing else would wake it. Who has the token may
//! first wait for its own timer, change the pages of the code in which others wait, or let some time pass, and then it
//! sends an interrupt: from vCPU to vCPU, a shared one, or the serial port's. The one it sent to may be going to sleep
//! just then.
//!
//! Each vCPU also has a timer that only watches. Where an interrupt is out for too long, whoever sees it first writes what
//! every vCPU waits for and what the interrupt controller has for it, and leaves the machine as it is, for whoever runs it
//! to look at. All watch, as a vCPU that lost an interrupt may hear of none any more.
//!
//! **Choices.** No duration is told, as a machine may be late, but none may be later than 3 seconds. A machine whose serial
//! port has no interrupt goes without.
use core::arch::asm;
use core::hint::spin_loop;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use bare::{GICD, GICR, SERIAL, SERIAL_SPI};

use crate::cpu::{Frame, enter, hook, user};
use crate::gic::{
    self, ACTIVATE, CONFIGURE, ENABLE, GROUP, NONE, PEND, PHYSICAL, VIRTUAL, acknowledge, end,
    frame, get, mark, put, send, set_priority,
};
use crate::mmu::{Granule, MEMORY, NOT_GLOBAL, Tables, USER, climb, fresh, reach, use_low};
use crate::programs::{EFFORT, now};
use crate::psci::cpu_off;
use crate::start::number;

const CPUS: usize = bare::RACERS;
/// How often each token is handed on.
const ROUNDS: u64 = 2_000;
/// What is out for so many seconds is lost.
const LOST: u64 = 3;

/// The code in which some wait: one page of it, which is changed, and another that it calls. Then both for EL0.
const LOW: u64 = 0x10_0000_0000;
const PAGE: u64 = 1 << 14;
const USERS: u64 = LOW + 4 * PAGE;
const KERNELS_AT: u64 = 0x1040;
const USERS_AT: u64 = 0x2000;

/// Interrupts: those from vCPU to vCPU are 1 to 7. Each vCPU has a shared one from here on, and the serial port has one.
const SHARED: u64 = 40;
const DEVICE: u64 = 32 + SERIAL_SPI as u64;
/// The serial port's events, for which of them it raises its interrupt, for which it does now, and the one event of
/// having room.
const RAW: u64 = SERIAL + 0x3c;
const RAISE: u64 = SERIAL + 0x38;
const RAISED: u64 = SERIAL + 0x40;
const ROOM: u32 = 1 << 5;

/// What a vCPU does, for the watch.
const WORKS: u64 = 0;
const SLEEPS: u64 = 1;
const IN_KERNEL: u64 = 2;
const IN_PROGRAM: u64 = 3;
const LOOKS: u64 = 4;
const SPINS: u64 = 5;
const AT_LOCK: u64 = 6;
const DOES: [&str; 7] = [
    "works",
    "sleeps in wfi",
    "runs a loop in a page that changes",
    "runs EL0 code in that page",
    "looks at isr_el1",
    "runs a loop",
    "waits in wfe",
];

/// What one vCPU and its senders know, on cache lines of its own.
#[repr(align(128))]
struct Cpu {
    /// How many interrupts were sent to it, and when and how the last one was. How many of them its handler knows of.
    sent: AtomicU64,
    at: AtomicU64,
    by: AtomicU64,
    seen: AtomicU64,
    /// Tokens for it that its handler has not seen, and those it has.
    coming: AtomicU64,
    held: AtomicU64,
    /// Its handler ran.
    interrupted: AtomicU64,
    /// When its timer fires, or 0.
    due: AtomicU64,
    does: AtomicU64,
    /// The longest that an interrupt took.
    worst: AtomicU64,
}
static ALL: [Cpu; CPUS] = [const {
    Cpu {
        sent: AtomicU64::new(0),
        at: AtomicU64::new(0),
        by: AtomicU64::new(0),
        seen: AtomicU64::new(0),
        coming: AtomicU64::new(0),
        held: AtomicU64::new(0),
        interrupted: AtomicU64::new(0),
        due: AtomicU64::new(0),
        does: AtomicU64::new(WORKS),
        worst: AtomicU64::new(0),
    }
}; CPUS];

/// How the tokens go: 1 in pairs that nobody else disturbs, 2 to anyone, and 3 is the end of it.
static WAY: AtomicU64 = AtomicU64::new(0);
const PAIRS: u64 = 1;
const ANYONE: u64 = 2;
const END: u64 = 3;
/// How often the tokens go on, all together, and how many of them are through.
static LEFT: AtomicU64 = AtomicU64::new(0);
static THROUGH: AtomicU64 = AtomicU64::new(0);
static READY: AtomicU64 = AtomicU64::new(0);
/// Who changes pages or uses the serial port: one at a time.
static CHANGES: AtomicU64 = AtomicU64::new(0);
static RAISES: AtomicU64 = AtomicU64::new(0);
/// Whom the serial port's interrupt is for, from 1, and how often it came to another or when the line was down already.
/// That is allowed: the architecture promises only that the controller sees in some finite time that a line went down, so
/// an interrupt may be taken once more after its handler has quieted the device and ended it. So a handler asks the device
/// first, as drivers do.
static RAISED_FOR: AtomicU64 = AtomicU64::new(0);
static SPURIOUS: AtomicU64 = AtomicU64::new(0);
/// Whether the serial port has an interrupt.
static HAS_DEVICE: AtomicU64 = AtomicU64::new(0);
/// The low half's tables, and the two frames of the page that changes.
static ROOT: AtomicU64 = AtomicU64::new(0);
static FRAMES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

struct Random(u64);
impl Random {
    fn new() -> Random {
        Random((now() << 8) + number() as u64 + 1)
    }
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) % limit
    }
}

fn seconds(ticks: u64) -> u64 {
    ticks / read!("cntfrq_el0")
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    code();
    gic::start();
    for cpu in 0..CPUS as u64 {
        shared(SHARED + cpu, 2);
    }
    shared(DEVICE, 0);
    mark(ENABLE, DEVICE);
    // The line before this one was sent, so there is room.
    say!("# {CPUS} vCPUs");
    HAS_DEVICE.store(u64::from(get(RAW) & ROOM != 0), SeqCst);
    say!("# the serial port's interrupt: {}", HAS_DEVICE.load(SeqCst));
    join();
    for cpu in 1..CPUS as u64 {
        crate::psci::start(cpu);
    }
    while READY.load(SeqCst) != CPUS as u64 {
        spin_loop();
    }
    let mut random = Random::new();
    let half = CPUS as u64 / 2;
    for (way, tokens, name) in [
        (PAIRS, half, "in pairs"),
        (ANYONE, 1, "one for all"),
        (ANYONE, half, "one for two"),
        (ANYONE, CPUS as u64, "one for each"),
    ] {
        let since = now();
        WAY.store(way, SeqCst);
        THROUGH.store(0, SeqCst);
        let rounds = ROUNDS * EFFORT.load(SeqCst) * tokens;
        LEFT.store(rounds, SeqCst);
        for token in 0..tokens {
            tell(&mut random, token as usize * 2 % CPUS, 1);
        }
        while THROUGH.load(SeqCst) != tokens {
            go_on(&mut random);
        }
        say!("{name}: every one came");
        let each = |ticks: u64| ticks * 1000 / (read!("cntfrq_el0") / 1_000_000);
        say!(
            "#   {} ns each time; {} more from the serial port",
            each(now() - since) / rounds,
            SPURIOUS.swap(0, SeqCst)
        );
        for (n, cpu) in ALL.iter().enumerate() {
            say!("#   vCPU {n}: the longest took {} ns", {
                each(cpu.worst.swap(0, SeqCst))
            });
        }
    }
    WAY.store(END, SeqCst);
    for cpu in 1..CPUS {
        tell(&mut random, cpu, 0);
    }
}

pub(crate) fn other() -> ! {
    join();
    let mut random = Random::new();
    while WAY.load(SeqCst) != END {
        go_on(&mut random);
    }
    cpu_off()
}

/// This vCPU's interrupts and tables.
fn join() {
    let own = number() as u64;
    gic::join();
    mark(ENABLE, VIRTUAL);
    mark(ENABLE, PHYSICAL);
    watch_from_now();
    gic::route(SHARED + own, own);
    mark(ENABLE, SHARED + own);
    hook(Some(raised));
    use_low(ROOT.load(SeqCst));
    READY.fetch_add(1, SeqCst);
}

/// A shared interrupt: 2 is one for each time, 0 one for as long as its line is up.
fn shared(interrupt: u64, edge: u32) {
    // All of its word.
    put(frame(interrupt) + GROUP + interrupt / 32 * 4, u32::MAX);
    set_priority(interrupt, 0xa0);
    let words = frame(interrupt) + CONFIGURE + interrupt / 16 * 4;
    let shift = interrupt % 16 * 2;
    put(words, get(words) & !(3 << shift) | edge << shift);
}

/// Writes the code and maps it.
fn code() {
    const RET: u32 = 0xd65f_03c0;
    const NOP: u32 = 0xd503_201f;
    let branch = |from: u64, to: u64| (to.wrapping_sub(from) / 4) as u32 & 0x03ff_ffff;
    let call = |from| 0x9400_0000 | branch(from, PAGE + KERNELS_AT);
    let back = |from, to| 0x1400_0000 | branch(from, to);
    let tables = Tables::new(Granule::K16);
    let other = fresh(1);
    put_code(other, KERNELS_AT, &[NOP, RET]);
    for place in &FRAMES {
        let frame = fresh(1);
        let kernels = [
            0xaa1e_03e9, // mov x9, x30
            0xf940_0001, // 1: ldr x1, [x0]
            0xb500_0061, // cbnz x1, 2f
            call(KERNELS_AT + 12),
            back(KERNELS_AT + 16, KERNELS_AT + 4),
            0xd65f_0120, // 2: ret x9
        ];
        put_code(frame, KERNELS_AT, &kernels);
        let users = [
            0x9100_0400, // 1: add x0, x0, #1
            call(USERS_AT + 4),
            back(USERS_AT + 8, USERS_AT),
        ];
        put_code(frame, USERS_AT, &users);
        place.store(frame, SeqCst);
    }
    maintain!("ic ialluis");
    for (at, bits) in [(LOW, 0), (USERS, USER)] {
        let bits = MEMORY | NOT_GLOBAL | bits;
        tables.map(at, 3, FRAMES[0].load(SeqCst), bits);
        tables.map(at + PAGE, 3, other, bits);
    }
    ROOT.store(tables.root, SeqCst);
}

fn put_code(frame: u64, at: u64, words: &[u32]) {
    for (at, word) in (frame + at..).step_by(4).zip(words) {
        put(at, *word);
        maintain!("dc cvau", reach::<u8>(at) as u64);
    }
}

/// One turn: hands on a token, or waits until there is one. Interrupts are masked but where it waits.
fn go_on(random: &mut Random) {
    let own = number();
    let me = &ALL[own];
    look();
    if me.held.load(SeqCst) == 0 {
        let ways = [
            SLEEPS, SLEEPS, SLEEPS, IN_KERNEL, IN_PROGRAM, LOOKS, SPINS, AT_LOCK,
        ];
        return wait(me, ways[random.below(8) as usize]);
    }
    me.held.fetch_sub(1, SeqCst);
    // The programs' tables have two numbers.
    set!("ttbr0_el1", ROOT.load(SeqCst) | (1 + random.below(2)) << 48);
    match random.below(16) {
        0..4 => change(random),
        4..8 => wait_for_timer(random, me),
        8 => pass(random.below(300_000)),
        9..14 => pass(random.below(3_000)),
        _ => {}
    }
    let left = LEFT.try_update(SeqCst, SeqCst, |left| left.checked_sub(1));
    if left.is_err() {
        THROUGH.fetch_add(1, SeqCst);
        return tell(random, 0, 0);
    }
    let to = match WAY.load(SeqCst) {
        PAIRS => own ^ 1,
        _ => random.below(CPUS as u64) as usize,
    };
    tell(random, to, 1);
}

/// Lets so many nanoseconds pass.
fn pass(time: u64) {
    let end = now() + time * (read!("cntfrq_el0") / 1_000_000) / 1000;
    while now() < end {
        spin_loop();
    }
}

/// Sends an interrupt, and a token with it or none.
fn tell(random: &mut Random, to: usize, tokens: u64) {
    let cpu = &ALL[to];
    let by = random.below(8);
    let device = by == 7
        && HAS_DEVICE.load(SeqCst) != 0
        && RAISES.compare_exchange(0, 1, SeqCst, SeqCst).is_ok();
    let interrupt = match by {
        _ if device => DEVICE,
        5.. => SHARED + to as u64,
        _ => 1 + by,
    };
    cpu.at.store(now(), SeqCst);
    cpu.by.store(interrupt, SeqCst);
    cpu.coming.fetch_add(tokens, SeqCst);
    cpu.sent.fetch_add(1, SeqCst);
    // SAFETY: only waits: what was written before is there for who gets the interrupt.
    unsafe { asm!("dsb sy") };
    match interrupt {
        DEVICE => {
            RAISED_FOR.store(1 + to as u64, SeqCst);
            gic::route(DEVICE, to as u64);
            put(RAISE, ROOM);
        }
        SHARED.. => mark(PEND, interrupt),
        _ => send(interrupt, 1 << to),
    }
}

/// Exceptions at EL1.
fn raised(frame: &mut Frame) {
    const FETCH: u64 = 0x21;
    match frame.vector {
        0x280 => serve(),
        // The page is gone for a moment: again.
        0x200 if frame.class() == FETCH => {}
        _ => unexpected(frame),
    }
}

fn unexpected(frame: &Frame) -> ! {
    say!("unexpected: {frame:x?}");
    crate::psci::off()
}

fn serve() {
    let me = &ALL[number()];
    let interrupt = acknowledge();
    if interrupt >= NONE {
        return;
    }
    let mut is_served = false;
    match interrupt {
        VIRTUAL => {
            // Not one that was on its way when the timer was served.
            let due = me.due.load(SeqCst);
            if due != 0 && now() >= due {
                set!("cntv_ctl_el0", 0);
                me.due.store(0, SeqCst);
                took(me, due);
            }
        }
        PHYSICAL => watch_from_now(),
        DEVICE if RAISED_FOR.load(SeqCst) == 1 + number() as u64 && get(RAISED) != 0 => {
            RAISED_FOR.store(0, SeqCst);
            put(RAISE, 0);
            is_served = true;
        }
        DEVICE => _ = SPURIOUS.fetch_add(1, SeqCst),
        _ => {}
    }
    // What was sent before this interrupt was taken comes with it.
    let sent = me.sent.load(SeqCst);
    if me.seen.swap(sent, SeqCst) != sent {
        took(me, me.at.load(SeqCst));
    }
    me.held.fetch_add(me.coming.swap(0, SeqCst), SeqCst);
    me.interrupted.store(1, SeqCst);
    end(interrupt);
    if is_served {
        RAISES.store(0, SeqCst);
    }
}

/// An interrupt that was sent or due at `since` is served now.
fn took(me: &Cpu, since: u64) {
    let took = now().saturating_sub(since);
    me.worst.fetch_max(took, SeqCst);
    if seconds(took) >= LOST {
        LATE.store(1 + number() as u64, SeqCst);
    }
}

/// Waits until the handler has run, in one of the ways. An interrupt that comes before the wait, while they are
/// masked, ends it.
fn wait(me: &Cpu, way: u64) {
    me.interrupted.store(0, SeqCst);
    me.does.store(way, SeqCst);
    match way {
        SLEEPS => {
            // SAFETY: only waits.
            unsafe { asm!("wfi") };
            gic::open();
        }
        IN_KERNEL => {
            // SAFETY: the code reads the one word and calls code that does nothing. The handler keeps all registers.
            unsafe {
                asm!("msr daifclr, #3", "blr {code}", "msr daifset, #3", "isb", code = in(reg) LOW + KERNELS_AT,
                    in("x0") me.interrupted.as_ptr(), clobber_abi("C"))
            };
        }
        IN_PROGRAM => {
            let mut frame = user(USERS + USERS_AT, 0, 0);
            // Interrupts let in.
            frame.spsr = 0;
            loop {
                enter(&mut frame);
                match (frame.vector, frame.class()) {
                    (0x480, _) => break serve(),
                    // The page is gone for a moment.
                    (0x400, 0x20) => {}
                    _ => unexpected(&frame),
                }
            }
        }
        LOOKS => {
            while gic::waiting() == (0, 0) {
                spin_loop();
            }
        }
        SPINS => {
            // SAFETY: the handler keeps all registers.
            unsafe { asm!("msr daifclr, #3", "isb") };
            while me.interrupted.load(SeqCst) == 0 {
                spin_loop();
            }
            // SAFETY: as before.
            unsafe { asm!("msr daifset, #3", "isb") };
        }
        _ => {
            let seen = me.seen.load(SeqCst);
            // SAFETY: only reads the one word, and waits until somebody writes it.
            unsafe {
                asm!("2:", "ldaxr {now}, [{at}]", "cmp {now}, {seen}", "b.ne 3f", "wfe", "b 2b", "3:", "clrex",
                    now = out(reg) _, at = in(reg) me.sent.as_ptr(), seen = in(reg) seen)
            };
        }
    }
    if way != SLEEPS {
        while me.interrupted.load(SeqCst) == 0 {
            gic::open();
        }
    }
    me.does.store(WORKS, SeqCst);
}

/// Waits for this vCPU's own timer.
fn wait_for_timer(random: &mut Random, me: &Cpu) {
    let second = read!("cntfrq_el0");
    let longest = match random.below(16) {
        0 => second / 300,
        // It fires while it is set.
        1..5 => 4,
        _ => second / 10_000,
    };
    let due = now() + random.below(longest);
    me.due.store(due, SeqCst);
    set!("cntv_cval_el0", due);
    set!("cntv_ctl_el0", 1);
    while me.due.load(SeqCst) != 0 {
        look();
        let ways = [SLEEPS, SLEEPS, SLEEPS, IN_KERNEL, IN_PROGRAM, LOOKS, SPINS];
        wait(me, ways[random.below(7) as usize]);
    }
}

/// Has the others look for code again, as an operating system does that maps and unmaps it. It stays the same code.
fn change(random: &mut Random) {
    if CHANGES.compare_exchange(0, 1, SeqCst, SeqCst).is_err() {
        return;
    }
    let tables = Tables {
        granule: Granule::K16,
        root: ROOT.load(SeqCst),
    };
    let (at, user) = [(LOW, 0), (USERS, USER)][random.below(2) as usize];
    let page = at >> 12;
    match random.below(5) {
        0 => maintain!("tlbi vaae1is", page),
        1 => maintain!("tlbi vmalle1is"),
        2 => {
            for (frame, at) in FRAMES
                .iter()
                .zip([KERNELS_AT, USERS_AT].into_iter().cycle())
            {
                maintain!("ic ivau", reach::<u8>(frame.load(SeqCst) + at) as u64);
            }
        }
        _ => {
            let frame = FRAMES[random.below(2) as usize].load(SeqCst);
            tables.set(at, 3, 0);
            maintain!("tlbi vaae1is", page);
            tables.map(at, 3, frame, MEMORY | NOT_GLOBAL | user);
        }
    }
    CHANGES.store(0, SeqCst);
}

/// Has this vCPU's other timer fire some time after an interrupt would be lost, so that it doesn't hide one that was.
fn watch_from_now() {
    set!(
        "cntp_cval_el0",
        read!("cntpct_el0") + (LOST + 1) * read!("cntfrq_el0")
    );
    set!("cntp_ctl_el0", 1);
}

/// When somebody looked last, how often the tokens had to go on then, and since when that is so.
static LOOKED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// Who served an interrupt that was as good as lost, from 1, and who tells of what is wrong.
static LATE: AtomicU64 = AtomicU64::new(0);
static TELLS: AtomicU64 = AtomicU64::new(0);

/// Looks whether an interrupt or a token is out for too long.
fn look() {
    let [last, left, since] = &LOOKED;
    let now = now();
    let before = last.load(SeqCst);
    let is_time = now.saturating_sub(before) >= read!("cntfrq_el0") / 4;
    // One looks, and the others go on.
    if !is_time || last.compare_exchange(before, now, SeqCst, SeqCst).is_err() {
        return;
    }
    let go_on = LEFT.load(SeqCst);
    if left.swap(go_on, SeqCst) != go_on || since.load(SeqCst) == 0 {
        since.store(now, SeqCst);
    }
    let late = |from: u64| seconds(now.saturating_sub(from)) >= LOST;
    let lost = |cpu: &Cpu| {
        let due = cpu.due.load(SeqCst);
        cpu.sent.load(SeqCst) != cpu.seen.load(SeqCst) && late(cpu.at.load(SeqCst))
            || due != 0 && late(due)
    };
    if !ALL.iter().any(lost) && !late(since.load(SeqCst)) && LATE.load(SeqCst) == 0
        || TELLS.compare_exchange(0, 1, SeqCst, SeqCst).is_err()
    {
        return;
    }
    say!(
        "lost, for {LOST} seconds or more, as vCPU {} sees it:",
        number()
    );
    if let who @ 1.. = LATE.load(SeqCst) {
        say!("vCPU {} was so late", who - 1);
    }
    for (n, cpu) in ALL.iter().enumerate() {
        tell_of(n as u64, cpu, now);
    }
    say!(
        "the serial port: taken {}, for {}, {} more, raises {:x}, has {:x}; shared interrupts: enabled {:x}, pending {:x}, active {:x}",
        RAISES.load(SeqCst),
        RAISED_FOR.load(SeqCst),
        SPURIOUS.load(SeqCst),
        get(RAISE),
        get(RAW),
        get(GICD + ENABLE + 4),
        get(GICD + PEND + 4),
        get(GICD + ACTIVATE + 4)
    );
    say!(
        "to go on {} times, {} through, the page taken {}",
        LEFT.load(SeqCst),
        THROUGH.load(SeqCst),
        CHANGES.load(SeqCst)
    );
    set!("cntp_ctl_el0", 0);
    loop {
        // SAFETY: only waits. The machine stays as it is.
        unsafe { asm!("wfi") };
    }
}

fn tell_of(n: u64, cpu: &Cpu, now: u64) {
    let ago = |at: u64| now.wrapping_sub(at) as i64 / (read!("cntfrq_el0") / 1_000_000) as i64;
    let [sent, seen, by, coming, held, due, at] = [
        &cpu.sent,
        &cpu.seen,
        &cpu.by,
        &cpu.coming,
        &cpu.held,
        &cpu.due,
        &cpu.at,
    ]
    .map(|of| of.load(SeqCst));
    let does = DOES[cpu.does.load(SeqCst) as usize];
    say!(
        "vCPU {n} {does}: {sent} sent, {seen} seen, the last was {by}, {} us ago",
        ago(at)
    );
    match due {
        0 => say!("  waits for no timer; tokens {coming} coming, {held} held"),
        _ => say!(
            "  its timer was due {} us ago; tokens {coming} coming, {held} held",
            ago(due)
        ),
    }
    let own = GICR + gic::REDISTRIBUTOR * n + 0x1_0000;
    say!(
        "  its interrupts: enabled {:x}, pending {:x}, active {:x}",
        get(own + ENABLE),
        get(own + PEND),
        get(own + ACTIVATE)
    );
}
