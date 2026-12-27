//! Reads, one after the other, and where the time of each went.
use core::fmt::{self, Write};

use crate::Machine;
use crate::virtio::{Ask, Disk, MOST, PAGE, SECTOR, SLOTS};

const READS: usize = 1000;
/// Not measured, before each part.
const WARM: usize = 200;

/// How the CPU waits for a read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// It looks at the queue, and has asked for no interrupt.
    Looking,
    /// It looks too, and the interrupt comes to a CPU that is awake.
    Awake,
    /// It sleeps until the interrupt, as a system does that has nothing else to do.
    Asleep,
}

const WAITS: [(Wait, &str); 3] = [
    (Wait::Looking, "looking"),
    (Wait::Awake, "awake"),
    (Wait::Asleep, "asleep"),
];

/// What is asked for at once: its name, how many requests, and bytes for each, or none for the disk's name.
const PARTS: [(&str, u64, u64); 7] = [
    ("the disk's name", 1, 0),
    ("4 KiB", 1, 4 << 10),
    ("16 KiB", 1, 16 << 10),
    ("64 KiB", 1, 64 << 10),
    ("256 KiB", 1, MOST),
    ("4 of 16 KiB", 4, 16 << 10),
    ("16 of 16 KiB", SLOTS, 16 << 10),
];

/// Ticks, since the request was begun, up to: the doorbell; its end; that the disk has taken the request; that it is done; that the
/// interrupt has been taken.
const STEPS: usize = 5;
const NAMES: [&str; STEPS] = ["written", "rung", "taken", "done", "told"];

#[derive(Debug)]
pub enum Trouble {
    /// The disk answered that it failed.
    Failed,
    /// What was read isn't what lies there.
    Wrong {
        at: u64,
        is: u64,
    },
    Small,
    /// A read was done, and no interrupt came for it.
    Lost,
    /// A read wasn't done within a second.
    Late,
    /// More interrupts than there was reason for.
    TooMany,
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Trouble::Failed => write!(f, "the disk failed"),
            Trouble::Wrong { at, is } => write!(f, "at {at:#x} lies {is:#x}"),
            Trouble::Small => write!(f, "the disk is too small"),
            Trouble::Lost => write!(f, "an interrupt was lost"),
            Trouble::Late => write!(f, "a read took over a second"),
            Trouble::TooMany => write!(f, "more interrupts than reasons"),
        }
    }
}

/// Room for the ticks of each step of each read.
pub type Times = [[u32; READS]; STEPS];

/// Measures all parts, a line for each: ticks of [`Machine::now`], the middle of all and the mean. The disk's 8 bytes at each whole 4 KiB say
/// where they lie.
pub fn all<M: Machine>(
    disk: &mut Disk<'_, M>,
    times: &mut Times,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let pages = disk.sectors * SECTOR / PAGE;
    if pages < 2 * MOST / PAGE {
        return Err(Trouble::Small);
    }
    let mut random = 0x9e37_79b9_7f4a_7c15u64;
    for (name, many, len) in PARTS {
        for (wait, how) in WAITS {
            for turn in 0..WARM + READS {
                let mut places = [0; SLOTS as usize];
                for place in &mut places[..many as usize] {
                    random ^= random << 13;
                    random ^= random >> 7;
                    random ^= random << 17;
                    *place = random % (pages - MOST / PAGE) * PAGE;
                }
                let steps = once(disk, wait, &places[..many as usize], len)?;
                if let Some(n) = turn.checked_sub(WARM) {
                    for (step, all) in steps.into_iter().zip(times.iter_mut()) {
                        all[n] = u32::try_from(step).unwrap_or(u32::MAX);
                    }
                }
            }
            // The serial port takes everything.
            let _ = write!(out, "{name}, {how}:");
            for (name, all) in NAMES.into_iter().zip(times.iter_mut()) {
                let mean = all.iter().map(|&ticks| u64::from(ticks)).sum::<u64>() / READS as u64;
                all.sort_unstable();
                let _ = write!(out, " {name} {} {mean}", all[READS / 2]);
            }
            let _ = writeln!(out);
        }
    }
    let _ = writeln!(out, "all was read");
    Ok(())
}

fn once<M: Machine>(
    disk: &mut Disk<'_, M>,
    wait: Wait,
    places: &[u64],
    len: u64,
) -> Result<[u64; STEPS], Trouble> {
    let machine = disk.machine;
    let (before, mut known) = (disk.asked(), machine.interrupts());
    let since = machine.now();
    for (slot, at) in (0..).zip(places) {
        let ask = match len {
            0 => Ask::Name,
            _ => Ask::Read {
                sector: at / SECTOR,
                len,
            },
        };
        disk.ask(slot, ask);
    }
    let all = disk.asked();
    disk.tell_at(if wait == Wait::Looking { before } else { all });
    let wanted = disk.show(before);
    let written = machine.now();
    if wanted {
        disk.ring();
    }
    let rung = machine.now();
    let (mut taken, mut done) = (rung, rung);
    if wait != Wait::Asleep {
        while disk.seen() != all {}
        taken = machine.now();
        while disk.done() != all {}
        done = machine.now();
    }
    match wait {
        Wait::Looking => {}
        Wait::Awake => while machine.interrupts() == known {},
        Wait::Asleep => {
            while disk.done() != all {
                machine.sleep(known);
                known = machine.interrupts();
            }
        }
    }
    let told = machine.now();
    machine.barrier();
    for (slot, &at) in (0..).zip(places) {
        if !disk.is_well(slot) {
            return Err(Trouble::Failed);
        }
        for page in (0..len).step_by(4096) {
            let is = disk.word(slot, page);
            if is != at + page {
                return Err(Trouble::Wrong { at: at + page, is });
            }
        }
    }
    Ok([written, rung, taken, done, told].map(|at| at - since))
}
