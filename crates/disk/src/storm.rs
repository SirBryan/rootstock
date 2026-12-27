//! Whether an interrupt of the disk's is ever lost, or sent twice: reads that each want one, while the CPU raises the same interrupt by
//! hand, and forbids and allows the disk's message, again and again. And whether QEMU ever sleeps through a request or its end: single
//! reads after pauses in which nothing happens.
use core::fmt::Write;

use crate::Machine;
use crate::measure::Trouble;
use crate::virtio::{Ask, Disk, PAGE, SECTOR, SLOTS};

/// What the CPU does while reads are out.
const KINDS: [(&str, bool, bool); 4] = [
    ("nothing else", false, false),
    ("the interrupt by hand", true, false),
    ("the message forbidden and allowed", false, true),
    ("both", true, true),
];

/// Reads `rounds` times all slots at once beside each of these. A read that is done without an interrupt within a second is an error, and
/// so is one interrupt more than there was reason for.
pub fn all<M: Machine>(
    disk: &mut Disk<'_, M>,
    rounds: u64,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let machine = disk.machine;
    for (name, by_hand, forbids) in KINDS {
        let first = machine.interrupts();
        let (mut asked, mut raised, mut forbidden) = (0, 0, 0);
        for round in 0..rounds {
            let before = disk.asked();
            for slot in 0..SLOTS {
                let sector = (round * 7 + slot) % (disk.sectors * SECTOR / PAGE) * PAGE / SECTOR;
                // One in four is done without a read, and so with the least time between.
                disk.ask(
                    slot,
                    if slot % 4 == 3 {
                        Ask::Name
                    } else {
                        Ask::Read { sector, len: 4096 }
                    },
                );
            }
            let all = disk.asked();
            let (mut seen, mut known) = (before, machine.interrupts());
            disk.tell_at(seen.wrapping_add(1));
            asked += 1;
            if disk.show(before) {
                disk.ring();
            }
            while seen != all {
                // What was done before the disk knew where to tell again needs no interrupt.
                if disk.done() == seen {
                    let until = machine.now() + machine.hertz();
                    while machine.interrupts() == known {
                        if by_hand {
                            disk.raise();
                            raised += 1;
                        }
                        if forbids {
                            disk.forbid(true);
                            disk.forbid(false);
                            forbidden += 1;
                        }
                        if machine.now() > until {
                            return Err(if disk.done() == seen {
                                Trouble::Late
                            } else {
                                Trouble::Lost
                            });
                        }
                    }
                }
                known = machine.interrupts();
                let done = disk.done();
                if done != seen && done != all {
                    disk.tell_at(done.wrapping_add(1));
                    asked += 1;
                }
                seen = done;
            }
            if !(0..SLOTS).all(|slot| disk.is_well(slot)) {
                return Err(Trouble::Failed);
            }
        }
        // One that is still on its way is not counted, as only too many are looked for.
        let came = u64::from(machine.interrupts().wrapping_sub(first));
        // The serial port takes everything.
        let _ = writeln!(
            out,
            "beside {name}: {} reads, {came} interrupts, {asked} asked for, {raised} raised by hand, forbidden {forbidden} times",
            rounds * SLOTS
        );
        if came > asked + raised {
            return Err(Trouble::TooMany);
        }
    }
    pauses(disk, rounds, out)?;
    let _ = writeln!(out, "all was read");
    Ok(())
}

/// One read at a time, each after a pause of up to 4 ms.
fn pauses<M: Machine>(
    disk: &mut Disk<'_, M>,
    rounds: u64,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let machine = disk.machine;
    let (mut longest, mut random) = (0, 0x9e37_79b9_7f4a_7c15u64);
    for round in 0..rounds {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        // As many of them short as long, so that some end just when QEMU goes to sleep.
        let until = machine.now()
            + ((machine.hertz() / 250) >> ((random >> 32) & 15)) * (random & 0xff) / 256;
        while machine.now() < until {}
        let (before, known) = (disk.asked(), machine.interrupts());
        disk.ask(
            0,
            Ask::Read {
                sector: round % (disk.sectors * SECTOR / PAGE) * PAGE / SECTOR,
                len: 4096,
            },
        );
        disk.tell_at(disk.asked());
        let since = machine.now();
        if disk.show(before) {
            disk.ring();
        }
        while machine.interrupts() == known {
            if machine.now() - since > machine.hertz() {
                return Err(if disk.done() == before {
                    Trouble::Late
                } else {
                    Trouble::Lost
                });
            }
        }
        longest = longest.max(machine.now() - since);
    }
    let _ = writeln!(
        out,
        "after pauses: {rounds} reads, the longest took {} us",
        longest * 1_000_000 / machine.hertz()
    );
    Ok(())
}
