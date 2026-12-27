//! What the monitor gets done beside vCPUs that all have work, as in a login: four run loops with calls of functions, each vCPU its own, and
//! others in every second. So there is always something new to be met, counted, and made better, and never a vCPU that rests.
//!
//! And the same (`starved`) with a flat stretch of functions behind each loop, as compilers make them: far more code than the nearer caches
//! have, so that the CPU waits for instructions most of the time, as it does in macOS. There whoever runs on the core's other thread
//! costs the most.
//!
//! The time of one turn says two things: what the vCPUs lose to that work, and by the end of each second what they have from it. The monitor's
//! log says how much of it was done.
use crate::cases::begin::compiled_function;
use crate::cases::common::{
    DATA, END, Line, PAGE, Program, RET, TEXT, first, run_el0, together, write,
};
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb, fresh};
use crate::psci::cpu_off;

const CPUS: u64 = 4;
const SECONDS: u64 = 12;
/// Of a vCPU in a second.
const LOOPS: u64 = 32;
/// Loops of a page, each with the function that it calls, and bytes between them.
const IN_PAGE: u64 = 4;
const APART: u64 = PAGE / IN_PAGE;
/// Turns at a time.
const TURNS: u64 = 256;
/// The functions, 4 KiB from one to the next, and how many of them come behind a loop.
const FLAT: u64 = 600;
const FLAT_AT_A_TIME: u64 = 24;
/// Behind all loops.
const FLAT_AT: u64 = TEXT + SECONDS * CPUS * LOOPS * APART;
/// Behind the functions: mov x10, x1; blr x0; and the end.
const CALL_AT: u64 = FLAT_AT + FLAT * 4096;
const FLAT_PAGES: u64 = FLAT * 4096 / PAGE + 1;
const CALL: [u32; 3] = [0xaa01_03ea, 0xd63f_0000, END];
/// Whether they are there.
static IS_FLAT: Line = Line::new();
/// Samples in a second.
const PARTS: u64 = 10;

static ROOT: Line = Line::new();
static READY: Line = Line::new();
/// The counter where the first second begins.
static BEGIN: Line = Line::new();
static DONE: [Line; CPUS as usize] = [const { Line::new() }; CPUS as usize];

const fn address(cpu: u64, second: u64, of: u64) -> u64 {
    TEXT + ((second * CPUS + cpu) * LOOPS + of) * APART
}

/// Eight instructions that read numbers from x10 on, with a branch, and change x9, x11 and x12.
fn block(chance: &mut u64) -> [u32; 8] {
    *chance ^= *chance << 13;
    *chance ^= *chance >> 7;
    *chance ^= *chance << 17;
    let r = *chance;
    let (number, bit) = ((r as u32 & 0x7ff) << 10, (r >> 11) as u32 & 31);
    let jump = match r >> 20 & 7 {
        0 => 0x3600_000b | bit << 19, // tbz w11, #bit
        1..4 => 0xb400_001f,          // cbz xzr
        _ => 0xb500_001f,             // cbnz xzr
    };
    [
        0x8b0b_0129,                            // add x9, x9, x11
        0xf940_014b | number,                   // ldr x11, [x10, #number]
        0xca09_016c,                            // eor x12, x11, x9
        jump | ((r >> 16) as u32 % 3 + 2) << 5, // over up to three
        0x9100_0529,                            // add x9, x9, #1
        0xaa0c_0d29,                            // orr x9, x9, x12, lsl #3
        0xd343_fd29,                            // lsr x9, x9, #3
        0xcb0b_018c,                            // sub x12, x12, x11
    ]
}

/// A loop of X1 turns for a vCPU, and the function behind it, which has a frame. The vCPU's stack is a page behind the numbers.
fn code(at: u64, cpu: u64, chance: &mut u64) {
    let mut words = [0; 100];
    let mut len = 0;
    let mut add = |some: &[u32]| {
        words[len..][..some.len()].copy_from_slice(some);
        len += some.len();
        len
    };
    // add x13, x0, #the page's end; mov sp, x13; mov x10, x0; mov x9, #0; mov x11, #0
    let end = ((cpu + 2) * (PAGE >> 12)) as u32;
    let to_end = 0x9140_000d | end << 10;
    let head = add(&[to_end, 0x9100_01bf, 0xaa00_03ea, 0xd280_0009, 0xd280_000b]);
    let blocks = 2 + *chance % 4;
    (0..blocks).for_each(|_| _ = add(&block(chance)));
    // bl over the five; subs x1, x1, #1
    let to = add(&[0x9400_0005, 0xf100_0421]);
    let back = (head as u32).wrapping_sub(to as u32) & 0x7_ffff;
    // b.ne head; mov x0, x9
    add(&[0x5400_0001 | back << 5, 0xaa09_03e0, END]);
    // stp x29, x30, [sp, #-32]!; str x19, [sp, #16]; mov x19, x11
    add(&[0xa9be_7bfd, 0xf900_0bf3, 0xaa0b_03f3]);
    (0..blocks / 2 + 1).for_each(|_| _ = add(&block(chance)));
    // add x9, x9, x19; ldr x19, [sp, #16]; ldp x29, x30, [sp], #32
    add(&[0x8b13_0129, 0xf940_0bf3, 0xa8c2_7bfd, RET]);
    write(at, &words[..len]);
}

pub(crate) fn run(is_flat: bool) -> ! {
    IS_FLAT.set(is_flat.into());
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let program = Program::new(1);
    let pages = SECONDS * CPUS * LOOPS / IN_PAGE;
    let text = fresh(pages);
    let mut chance = 0x9e37_79b9_7f4a_7c15;
    for of in 0..pages * IN_PAGE {
        code(text + of * APART, of / LOOPS % CPUS, &mut chance);
    }
    let flat = fresh(FLAT_PAGES);
    for of in 0..FLAT {
        block(&mut chance);
        compiled_function(flat + of * 4096, chance);
    }
    write(flat + FLAT * 4096, &CALL);
    maintain!("ic ialluis");
    for page in 0..pages {
        program.code(TEXT + page * PAGE, text + page * PAGE);
    }
    for page in 0..FLAT_PAGES {
        program.code(FLAT_AT + page * PAGE, flat + page * PAGE);
    }
    let data = fresh(1);
    for at in (0..PAGE).step_by(8) {
        block(&mut chance);
        write(data + at, &[chance as u32, (chance >> 32) as u32]);
    }
    program.data(DATA, data);
    for page in 1..=CPUS {
        program.data(DATA + page * PAGE, fresh(1));
    }
    program.go_first();
    ROOT.set(program.root());
    together(CPUS);
    READY.wait_for(|ready| ready == CPUS - 1);
    let mut all = Samples::begin("a turn, of all the time");
    let mut new = Samples::beside("a turn, in the first 0.1 s of new code");
    let mut known = Samples::beside("a turn, in the last 0.5 s of it");
    let (hz, begin) = (read!("cntfrq_el0"), now());
    BEGIN.set(begin);
    let (mut part, mut since, mut before) = (0, begin, 0);
    while part < SECONDS * PARTS {
        go(0, begin, hz);
        let time = now();
        if time - begin < (part + 1) * hz / PARTS {
            continue;
        }
        let done = DONE.iter().map(Line::get).sum::<u64>();
        let (ticks, turns) = ((time - since) * CPUS, done - before);
        all.add(ticks, turns);
        match part % PARTS {
            0 => new.add(ticks, turns),
            5.. => known.add(ticks, turns),
            _ => {}
        }
        (part, since, before) = (part + 1, time, done);
    }
    all.tell();
    new.tell();
    known.tell();
    READY.wait_for(|ready| ready == 0);
}

/// Each loop of this second's once.
fn go(cpu: u64, begin: u64, hz: u64) {
    let second = ((now() - begin) / hz).min(SECONDS - 1);
    for of in 0..LOOPS {
        run_el0(address(cpu, second, of), DATA, TURNS);
        if IS_FLAT.get() != 0 {
            for n in 0..FLAT_AT_A_TIME {
                // All in turn, each vCPU at a place of its own.
                let n = (of * FLAT_AT_A_TIME + n + cpu * FLAT / CPUS) % FLAT;
                run_el0(CALL_AT, FLAT_AT + n * 4096, DATA);
            }
        }
        DONE[cpu as usize].add(TURNS);
    }
}

pub(crate) fn other(number: usize) -> ! {
    first(ROOT.get());
    READY.add(1);
    let begin = BEGIN.wait_for(|begin| begin != 0);
    let hz = read!("cntfrq_el0");
    while now() - begin < SECONDS * hz {
        go(number as u64, begin, hz);
    }
    READY.add(u64::MAX);
    cpu_off()
}
