//! Who worked and who waited in a part of a case, by the monitor's timeline: `timeline.rs` in the monitor has its form.

use std::fmt::{self, Display, Formatter};

const MAGIC: &[u8] = b"RTSTIML1";
const HEADER: usize = 8192;
const RECORD: usize = 32;
const INSTANT: u32 = 1 << 31;
/// The marks with which a case begins a part and ends it.
const BEGIN: u32 = 41 << 16 | 1;
const END: u32 = 41 << 16 | 2;

/// What a vCPU does, and for the last four doesn't do.
const NAMES: [&str; 7] = [
    "EL0's code",
    "EL1's code",
    "in the monitor",
    "waits for a lock",
    "waits for vCPUs",
    "watches",
    "sleeps",
];

const MONITOR: usize = 2;

fn what(state: u32) -> usize {
    match (state >> 16, state & 1) {
        (1, 0) => 0,
        (1, _) => 1,
        (25, _) => 3,
        (31, _) => 4,
        (35, _) => 5,
        (21, _) => 6,
        _ => MONITOR,
    }
}

/// For each vCPU, how long it did each of [`NAMES`], and how long the host had no CPU for it; for how long so many of them were
/// at work at once. In us.
pub(crate) struct Whose {
    all: f64,
    vcpus: Vec<([f64; NAMES.len()], f64)>,
    at_work: Vec<f64>,
    /// The part began before what the rings still have.
    is_cut: bool,
}

/// From when to when, in which state, with how much of it in the monitor and in code besides, and without a CPU.
struct Stretch {
    from: u64,
    to: u64,
    state: u32,
    visits: [u32; 2],
    stolen: u32,
}

fn number(bytes: &[u8], at: usize) -> Option<u64> {
    let its = bytes.get(at..at + 8)?;
    Some(u64::from_le_bytes(its.try_into().ok()?))
}

fn half(bytes: &[u8], at: usize) -> Option<u32> {
    let its = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes(its.try_into().ok()?))
}

impl Whose {
    /// Of the last part that has ended. `None` if there is none, or the monitor keeps no timeline.
    pub(crate) fn read(bytes: &[u8]) -> Option<Whose> {
        if !bytes.starts_with(MAGIC) {
            return None;
        }
        let head = |n: usize| number(bytes, 8 * n);
        let (cpus, hz, ring) = (head(1)? as usize, head(2)?, head(3)? as usize);
        let (mut marks, mut all, mut oldest) = (Vec::new(), Vec::new(), Vec::new());
        for cpu in 0..cpus {
            let its = |n: usize| number(bytes, 64 * (cpu + 1) + 8 * n);
            let written = its(0)? as usize;
            let mut stretches: Vec<Stretch> = Vec::new();
            for n in written.saturating_sub(ring)..written {
                let at = HEADER + (cpu * ring + n % ring) * RECORD;
                let (from, state) = (number(bytes, at)?, half(bytes, at + 8)?);
                if state & INSTANT != 0 {
                    marks.push((from, state & !INSTANT));
                    continue;
                }
                if let Some(before) = stretches.last_mut() {
                    before.to = from;
                }
                stretches.push(Stretch {
                    from,
                    to: from,
                    state,
                    visits: [half(bytes, at + 12)?, half(bytes, at + 16)?],
                    stolen: half(bytes, at + 20)?,
                });
            }
            // The one that isn't over.
            let (state, from) = (its(3)? as u32, its(4)?);
            if from != 0 {
                if let Some(before) = stretches.last_mut() {
                    before.to = from;
                }
                stretches.push(Stretch {
                    from,
                    to: u64::MAX,
                    state,
                    visits: [0; 2],
                    stolen: 0,
                });
            }
            if written > ring {
                oldest.extend(stretches.first().map(|stretch| stretch.from));
            }
            all.push(stretches);
        }
        marks.sort_unstable();
        let end = marks.iter().rposition(|&(_, mark)| mark == END)?;
        let begin = marks[..end].iter().rfind(|&&(_, mark)| mark == BEGIN);
        // What a ring that has gone round still has.
        let oldest = oldest.into_iter().max().unwrap_or(0);
        let (from, to) = (begin.map_or(oldest, |begin| begin.0), marks[end].0);
        let us = |ticks: f64| ticks * 1e6 / hz as f64;
        let (mut vcpus, mut turns) = (Vec::new(), Vec::new());
        for stretches in &all {
            let (mut its, mut stolen) = ([0.0; NAMES.len()], 0.0);
            for stretch in stretches {
                let (since, until) = (stretch.from.max(from), stretch.to.min(to));
                if since >= until {
                    continue;
                }
                let part = (until - since) as f64;
                let share = part / (stretch.to - stretch.from) as f64;
                let [monitor, code] = stretch.visits.map(|visits| f64::from(visits) * share);
                let what = what(stretch.state);
                its[what] += us(part - monitor - code);
                its[MONITOR] += us(monitor);
                // The other level's, or in a stretch of the monitor's most likely the kernel's.
                its[usize::from(what != 1)] += us(code);
                stolen += f64::from(stretch.stolen) * share / 1000.0;
                if what <= MONITOR {
                    turns.extend([(since, 1), (until, -1)]);
                }
            }
            vcpus.push((its, stolen));
        }
        turns.sort_unstable();
        let mut at_work = vec![0.0; cpus + 1];
        let (mut last, mut now) = (from, 0_isize);
        for (at, change) in turns.into_iter().chain([(to, 0)]) {
            if let Some(sum) = at_work.get_mut(now.unsigned_abs()) {
                *sum += us((at - last) as f64);
            }
            (last, now) = (at, now + change);
        }
        Some(Whose {
            all: us(to.saturating_sub(from) as f64),
            vcpus,
            at_work,
            is_cut: begin.is_none() || from < oldest,
        })
    }
}

impl Display for Whose {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let share = |us: f64| us / self.all.max(1.0) * 100.0;
        write!(f, "    {:8.1} ms, in %:", self.all / 1000.0)?;
        NAMES.iter().try_for_each(|name| write!(f, " {name:>16}"))?;
        writeln!(f, " {:>16}", "without a CPU")?;
        for (cpu, (its, stolen)) in self.vcpus.iter().enumerate() {
            write!(f, "    vCPU {cpu:<16}")?;
            its.iter()
                .chain([stolen])
                .try_for_each(|&us| write!(f, " {:>16.1}", share(us)))?;
            writeln!(f)?;
        }
        write!(f, "    at work at once:")?;
        for (count, &us) in self.at_work.iter().enumerate() {
            write!(f, " {count}: {:.1} %", share(us))?;
        }
        if self.is_cut {
            write!(f, "\n    the rings no longer have the beginning of it")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{BEGIN, END, HEADER, INSTANT, MAGIC, Whose};

    /// The block of vCPUs with these records in rings of 4: when, which state, and what of it was in the monitor.
    fn block(rings: &[&[(u64, u32, u32)]]) -> Vec<u8> {
        let mut bytes = vec![0; HEADER + rings.len() * 4 * 32];
        let mut put = |at: usize, value: &[u8]| bytes[at..at + value.len()].copy_from_slice(value);
        put(0, MAGIC);
        for (n, value) in [rings.len() as u64, 1_000_000, 4].into_iter().enumerate() {
            put(8 * (n + 1), &value.to_le_bytes());
        }
        for (cpu, ring) in rings.iter().enumerate() {
            put(64 * (cpu + 1), &(ring.len() as u64).to_le_bytes());
            for (n, (when, state, monitor)) in ring.iter().enumerate() {
                let at = HEADER + (cpu * 4 + n % 4) * 32;
                put(at, &when.to_le_bytes());
                put(at + 8, &state.to_le_bytes());
                put(at + 12, &monitor.to_le_bytes());
            }
        }
        bytes
    }

    const CODE: u32 = 1 << 16;
    const SLEEP: u32 = 21 << 16;

    #[test]
    fn a_part_is_what_lies_between_its_marks() {
        let bytes = block(&[
            &[
                (0, CODE, 20),
                (100, INSTANT | BEGIN, 0),
                (200, INSTANT | END, 0),
                (200, SLEEP, 0),
            ],
            &[(50, SLEEP, 0), (150, CODE, 0), (250, SLEEP, 0)],
        ]);
        let whose = Whose::read(&bytes).expect("a part");
        assert_eq!(whose.all, 100.0);
        assert_eq!(whose.vcpus[0].0, [90.0, 0.0, 10.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(whose.vcpus[1].0, [50.0, 0.0, 0.0, 0.0, 0.0, 0.0, 50.0]);
        assert_eq!(whose.at_work, [0.0, 50.0, 50.0]);
        assert!(!whose.is_cut);
    }

    #[test]
    fn a_part_whose_beginning_is_gone_says_so() {
        let bytes = block(&[&[
            (100, INSTANT | BEGIN, 0),
            (110, CODE, 0),
            (120, SLEEP, 0),
            (130, CODE, 0),
            (200, INSTANT | END, 0),
        ]]);
        let whose = Whose::read(&bytes).expect("a part");
        assert_eq!((whose.all, whose.is_cut), (90.0, true));
        assert!(Whose::read(b"").is_none());
    }
}
