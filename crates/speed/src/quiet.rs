//! Measuring on a machine that others use: on the core that has the least to do, and in time on a CPU, which stands
//! still while the kernel runs somebody else there.

use std::fs;
use std::mem;
use std::thread;
use std::time::{Duration, Instant};

/// Has this thread, and all threads and processes it starts from now on, run on the cores that did the least just now:
/// on all their threads, so that what runs beside a program is its own machine and not somebody else.
///
/// Without what it needs to know, everything stays as it is.
pub(crate) fn go_to_quiet_cores(count: usize) -> Others {
    const LOOK: Duration = Duration::from_millis(200);
    let allowed = allowed().unwrap_or_default();
    let before = busy();
    thread::sleep(LOOK);
    let after = busy();
    let spent = |cpu: usize| {
        let at = |times: &[u64]| times.get(cpu).copied().unwrap_or(u64::MAX);
        at(&after).saturating_sub(at(&before))
    };
    let cores = allowed.iter().filter_map(|&cpu| {
        let threads = threads_of(cpu)?;
        let whole = threads.iter().all(|thread| allowed.contains(thread));
        // Each core once, by its first thread.
        (whole && threads.first() == Some(&cpu)).then_some(threads)
    });
    let cores: Vec<(u64, Vec<usize>)> = cores.map(|c| (speed_of(c[0]), c)).collect();
    let fastest = cores.iter().map(|(speed, _)| *speed).max().unwrap_or(0);
    let mut quiet: Vec<_> = cores
        .into_iter()
        .filter(|(speed, _)| is_fast(*speed, fastest))
        .map(|(_, threads)| threads)
        .collect();
    quiet.sort_by_key(|threads| threads.iter().map(|&cpu| spent(cpu)).sum::<u64>());
    let cpus = quiet.into_iter().take(count).flatten();
    let cpus: Vec<usize> = cpus.collect();
    if !cpus.is_empty() {
        // SAFETY: a set of numbers, all zero.
        let mut set: libc::cpu_set_t = unsafe { mem::zeroed() };
        for &cpu in &cpus {
            // SAFETY: it was in such a set before.
            unsafe { libc::CPU_SET(cpu, &mut set) };
        }
        // SAFETY: it reads the set. If it fails, everything stays as it is.
        unsafe { libc::sched_setaffinity(0, size_of_val(&set), &raw const set) };
    }
    Others::on(cpus)
}

/// What other programs do on some CPUs from the moment this is made.
pub(crate) struct Others {
    cpus: Vec<usize>,
    since: Instant,
    /// Nanoseconds that anybody has run there, and that this process and its children have run, until then.
    before: [u64; 2],
}

impl Others {
    fn on(cpus: Vec<usize>) -> Others {
        Others {
            before: Others::ran(&cpus),
            since: Instant::now(),
            cpus,
        }
    }

    fn ran(cpus: &[usize]) -> [u64; 2] {
        let all = busy();
        let ticks = cpus.iter().filter_map(|&cpu| all.get(cpu)).sum::<u64>();
        // SAFETY: a number.
        let of_a_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        // SAFETY: numbers, all zero.
        let mut children: libc::rusage = unsafe { mem::zeroed() };
        // SAFETY: it writes the usage.
        unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &raw mut children) };
        let nanoseconds =
            |time: libc::timeval| time.tv_sec as u64 * 1_000_000_000 + time.tv_usec as u64 * 1000;
        let own = on_cpu(None) + nanoseconds(children.ru_utime) + nanoseconds(children.ru_stime);
        [ticks * (1_000_000_000 / of_a_second), own]
    }

    /// The part of these CPUs' time that others have had.
    pub(crate) fn share(&self) -> f64 {
        let [anybody, own] = Others::ran(&self.cpus);
        let anybody = anybody.saturating_sub(self.before[0]);
        let others = anybody.saturating_sub(own - self.before[1]);
        others as f64 / (self.since.elapsed().as_nanos() as f64 * self.cpus.len().max(1) as f64)
    }
}

/// The CPUs this process could use when it began.
fn allowed() -> Option<Vec<usize>> {
    static FIRST: std::sync::OnceLock<Option<Vec<usize>>> = std::sync::OnceLock::new();
    FIRST
        .get_or_init(|| {
            // SAFETY: a set of numbers, all zero.
            let mut set: libc::cpu_set_t = unsafe { mem::zeroed() };
            // SAFETY: it writes the set.
            if unsafe { libc::sched_getaffinity(0, size_of_val(&set), &raw mut set) } != 0 {
                return None;
            }
            // SAFETY: below the size of the set.
            let has = |cpu: &usize| unsafe { libc::CPU_ISSET(*cpu, &set) };
            Some((0..libc::CPU_SETSIZE as usize).filter(has).collect())
        })
        .clone()
}

/// What each CPU has done since the machine started, in the kernel's unit.
fn busy() -> Vec<u64> {
    let text = fs::read_to_string("/proc/stat").unwrap_or_default();
    let mut all = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let cpu = words.next().and_then(|name| name.strip_prefix("cpu"));
        let Some(Ok(cpu)) = cpu.map(str::parse::<usize>) else {
            continue;
        };
        // User, nice, system, idle, waiting for a disk, interrupts of two kinds, and time the host took. Interrupts
        // count for nobody: those of a program's own threads would pass for somebody else's work.
        let times: Vec<u64> = words.filter_map(|word| word.parse().ok()).collect();
        let left_out = times.iter().skip(3).take(4).sum::<u64>();
        if all.len() <= cpu {
            all.resize(cpu + 1, u64::MAX);
        }
        all[cpu] = times.iter().take(8).sum::<u64>() - left_out;
    }
    all
}

fn threads_of(cpu: usize) -> Option<Vec<usize>> {
    let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list");
    listed(fs::read_to_string(path).ok()?.trim())
}

/// The numbers of a list as `0,8` or `0-1`.
fn listed(list: &str) -> Option<Vec<usize>> {
    let mut all = Vec::new();
    for part in list.split(',') {
        let (from, to) = part.split_once('-').unwrap_or((part, part));
        all.extend(from.parse::<usize>().ok()?..=to.parse().ok()?);
    }
    Some(all)
}

/// Whether a core of this highest clock is one of the fast ones. Some CPUs have slower cores beside those, by 15 % or more, and let two of
/// the fast ones go a few per cent above the others: with only those two, four vCPUs share two cores.
fn is_fast(speed: u64, fastest: u64) -> bool {
    speed * 10 >= fastest * 9
}

fn speed_of(cpu: usize) -> u64 {
    let path = format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/cpuinfo_max_freq");
    let text = fs::read_to_string(path).unwrap_or_default();
    // The fast cores of one CPU differ by some per cent.
    text.trim().parse::<u64>().unwrap_or(0) / 500_000
}

/// Nanoseconds that all threads of a process have run on a CPU, a virtual machine's vCPUs included: this one's, or
/// that of a child.
pub(crate) fn on_cpu(process: Option<u32>) -> u64 {
    let mut clock = libc::CLOCK_PROCESS_CPUTIME_ID;
    if let Some(process) = process {
        // SAFETY: it writes the clock's number.
        unsafe { libc::clock_getcpuclockid(process as libc::pid_t, &raw mut clock) };
    }
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: it writes the time.
    unsafe { libc::clock_gettime(clock, &raw mut time) };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// What the kernel says of its huge pages, 2 MiB each. A machine's memory is made of them where there are any free, and
/// where there are none, its vCPU's thread may first have to move others' pages together.
pub(crate) struct Memory {
    /// Huge pages given at a fault, faults that got a small one instead, and times that a thread moved pages for one.
    counts: [u64; 3],
    /// MiB.
    free: u64,
    /// Those of the free memory that lie in one piece of at least 2 MiB.
    huge: u64,
}

impl Memory {
    pub(crate) fn now() -> Memory {
        let read = |path| fs::read_to_string(path).unwrap_or_default();
        Memory::of(
            &read("/proc/vmstat"),
            &read("/proc/meminfo"),
            &read("/proc/buddyinfo"),
        )
    }

    fn of(vmstat: &str, meminfo: &str, buddyinfo: &str) -> Memory {
        let named = |text: &str, name: &str| {
            let mut lines = text.lines().map(str::split_whitespace);
            let mut line =
                lines.find_map(|mut words| (words.next() == Some(name)).then_some(words));
            let number = line.as_mut().and_then(Iterator::next);
            number.and_then(|number| number.parse::<u64>().ok())
        };
        let count = |name| named(vmstat, name).unwrap_or(0);
        // `Node 0, zone Normal`, and then how many free pieces there are of 1, 2, 4 and so on pages.
        let huge = buddyinfo.lines().flat_map(|line| {
            let pieces = line.split_whitespace().skip(4).enumerate().skip(9);
            pieces.map(|(order, count)| count.parse::<u64>().unwrap_or(0) << order)
        });
        Memory {
            counts: ["thp_fault_alloc", "thp_fault_fallback", "compact_stall"].map(count),
            free: named(meminfo, "MemFree:").unwrap_or(0) >> 10,
            huge: huge.sum::<u64>() >> 8,
        }
    }

    /// The counts since then, and what is free now.
    pub(crate) fn since(&self, then: &Memory) -> String {
        let [given, small, stalls] =
            std::array::from_fn(|n| self.counts[n].saturating_sub(then.counts[n]));
        let Memory { free, huge, .. } = self;
        format!(
            "huge pages {given}, small ones instead {small}, stalls {stalls}; {free} MiB free, {huge} of them huge"
        )
    }
}

/// The middle one, and the least and the largest.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Middle {
    pub(crate) middle: f64,
    pub(crate) least: f64,
    pub(crate) most: f64,
}

impl Middle {
    pub(crate) fn of(mut numbers: Vec<f64>) -> Middle {
        numbers.sort_by(f64::total_cmp);
        let at = |n: usize| numbers.get(n).copied().unwrap_or(f64::NAN);
        let half = numbers.len() / 2;
        let middle = if numbers.len() % 2 == 0 {
            f64::midpoint(at(half.wrapping_sub(1)), at(half))
        } else {
            at(half)
        };
        Middle {
            middle,
            least: at(0),
            most: at(numbers.len().wrapping_sub(1)),
        }
    }

    pub(crate) fn per_cent(self) -> Middle {
        Middle {
            middle: self.middle * 100.0,
            least: self.least * 100.0,
            most: self.most * 100.0,
        }
    }

    /// How far apart the least and the largest are, beside the middle one.
    pub(crate) fn spread(self) -> f64 {
        (self.most - self.least) / self.middle
    }
}

#[cfg(test)]
mod tests {
    use super::{Memory, Middle, is_fast, listed, on_cpu};
    use std::hint::spin_loop;
    use std::thread::sleep;
    use std::time::Duration;

    #[test]
    fn fast_cores_are_all_that_go_nearly_as_fast_as_the_fastest() {
        let fast =
            |clocks: &[u64]| -> Vec<bool> { clocks.iter().map(|&c| is_fast(c, 5400)).collect() };
        // The two best cores, the other large ones and a small one of a 13th-generation Core.
        assert_eq!(fast(&[5400, 5200, 4100]), [true, true, false]);
        assert!(is_fast(0, 0), "a machine that doesn't say");
    }

    #[test]
    fn the_middle_is_between_the_two_in_the_middle() {
        let of = |numbers: &[f64]| Middle::of(numbers.to_vec());
        assert_eq!(of(&[3.0, 1.0, 2.0]).middle, 2.0);
        let four = of(&[4.0, 1.0, 2.0, 3.0]);
        assert_eq!((four.middle, four.least, four.most), (2.5, 1.0, 4.0));
        assert_eq!(four.spread(), 1.2);
        assert_eq!(four.per_cent().middle, 250.0);
        assert_eq!(of(&[5.0]).spread(), 0.0);
        assert!(of(&[]).middle.is_nan());
    }

    #[test]
    fn a_start_is_told_the_huge_pages_that_it_got() {
        let of = |given, small| {
            let counts =
                format!("thp_fault_alloc {given}\nthp_fault_fallback {small}\ncompact_stall 7\n");
            // 3 pieces of 2 MiB and one of 4, and many small ones.
            let pieces = "Node 0, zone   Normal  900 1 1 1 1 1 1 1 1 3 1\n";
            Memory::of(&counts, "MemTotal: 99 kB\nMemFree:  2048000 kB\n", pieces)
        };
        assert_eq!(
            of(110, 25).since(&of(100, 5)),
            "huge pages 10, small ones instead 20, stalls 0; 2000 MiB free, 10 of them huge"
        );
    }

    #[test]
    fn a_list_of_threads_has_numbers_and_ranges() {
        assert_eq!(listed("0,8"), Some(vec![0, 8]));
        assert_eq!(listed("2-3"), Some(vec![2, 3]));
        assert_eq!(listed("x"), None);
    }

    #[test]
    fn time_on_a_cpu_stands_still_while_all_threads_sleep() {
        let start = on_cpu(None);
        while on_cpu(None) < start + 2_000_000 {
            spin_loop();
        }
        // Other tests of this process may run beside this one, but not for as long as it sleeps.
        let before = on_cpu(Some(std::process::id()));
        sleep(Duration::from_millis(300));
        assert!(on_cpu(Some(std::process::id())) - before < 200_000_000);
    }
}
