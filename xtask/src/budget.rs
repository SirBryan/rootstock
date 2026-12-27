//! `cargo xtask budget`: what a run's time went to, from the log of a monitor with its feature `counts`.
//!
//! The log has sums since the start, one every ten seconds. The budget is of what lies between two of them, as shares
//! of the time that the vCPUs were awake, and says what of it is counting itself.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::process::ExitCode;

const USAGE: &str = "\
usage: cargo xtask budget LOG [FROM TO]

LOG is a monitor's with counts, or what `cargo xtask speed --where --whole` prints. The budget is of the time from FROM
to TO, in seconds of the ARM machine's; without them, of each program's run or of the longest sum.";

/// Shares of less than this, in per cent, are told together.
const LEAST: f64 = 0.1;

pub(crate) fn run(arguments: &[&str]) -> ExitCode {
    let between = match arguments {
        [_] => Some(None),
        [_, from, to] => match (from.parse(), to.parse()) {
            (Ok(from), Ok(to)) => Some(Some((from, to))),
            _ => None,
        },
        _ => None,
    };
    let (Some(file), Some(between)) = (arguments.first(), between) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let budget = fs::read(file)
        .map_err(|error| error.to_string())
        .and_then(|log| of_each(&String::from_utf8_lossy(&log), between));
    match budget {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("xtask: {file}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// What the log says since its start.
#[derive(Clone, Default)]
struct Sum {
    /// Milliseconds of all vCPUs together, asleep or not.
    all: f64,
    /// Of each thing how often, and how many milliseconds.
    lines: BTreeMap<String, (f64, f64)>,
    counting: Option<Counting>,
}

/// What it takes to count.
#[derive(Clone, Copy)]
struct Counting {
    /// Nanoseconds of a change of the reason, and of a part.
    change: f64,
    part: f64,
    /// Instructions that were timed.
    timed: f64,
    vcpus: f64,
}

fn sums(log: &str) -> Vec<Sum> {
    let mut sums: Vec<Sum> = Vec::new();
    for line in log.lines() {
        let Some((_, line)) = line.split_once("counts: ") else {
            continue;
        };
        if let Some((all, _)) = line.split_once(" ms on all vCPUs together") {
            let all = all.trim().parse().unwrap_or_default();
            sums.push(Sum {
                all,
                ..Sum::default()
            });
        } else if let Some(sum) = sums.last_mut() {
            if let Some(costs) = line.strip_prefix("counting takes ") {
                sum.counting = counting(costs);
            } else if let Some((name, times, nanoseconds, share)) = thing(line) {
                // The share has the fewer digits of the two where a thing came often and is short.
                let by_share = share / 100.0 * sum.all;
                let by_each = times * nanoseconds / 1e6;
                let milliseconds = if nanoseconds < 100.0 && share >= 1.0 {
                    by_share
                } else {
                    by_each
                };
                sum.lines.insert(name.to_owned(), (times, milliseconds));
            }
        }
    }
    sums
}

/// `counts:   8.30 %      16420 times     6131 ns  link`, from its share on: name, times, nanoseconds each, share.
fn thing(line: &str) -> Option<(&str, f64, f64, f64)> {
    let (share, rest) = line.split_once(" % ")?;
    let (times, rest) = rest.split_once(" times ")?;
    let (nanoseconds, name) = rest.split_once(" ns  ")?;
    // Those lines whose share has words before it are parts of others.
    let number = |text: &str| text.trim().parse().ok();
    Some((name, number(times)?, number(nanoseconds)?, number(share)?))
}

/// Numbers of picoseconds, instructions and vCPUs, in the order of the monitor's line.
fn counting(costs: &str) -> Option<Counting> {
    let mut numbers = costs.split(' ').filter_map(|word| word.parse::<f64>().ok());
    Some(Counting {
        change: numbers.next()? / 1000.0,
        part: numbers.next()? / 1000.0,
        timed: numbers.next()?,
        vcpus: numbers.next()?,
    })
}

/// The budgets of a log's runs, if it says where each begins.
fn of_each(log: &str, between: Option<(f64, f64)>) -> Result<String, String> {
    let is_head = |line: &str| line.contains(" start: ") && line.contains(" ms, load ");
    let mut runs: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in log.lines() {
        if is_head(line) {
            runs.push((line, Vec::new()));
        } else if let Some((_, lines)) = runs.last_mut() {
            lines.push(line);
        }
    }
    if runs.is_empty() {
        return of(log, between);
    }
    let mut text = String::new();
    for (head, lines) in runs {
        let budget = of(&lines.join("\n"), between)?;
        let _ = writeln!(text, "{head}\n{budget}");
    }
    Ok(text)
}

fn of(log: &str, between: Option<(f64, f64)>) -> Result<String, String> {
    let sums = sums(log);
    let longest = sums.iter().max_by(|a, b| a.all.total_cmp(&b.all));
    let Some(longest) = longest else {
        return Err("no counts in it: was the monitor built with that feature?".to_owned());
    };
    let (from, to) = match (between, longest.counting) {
        (None, _) => (Sum::default(), longest.clone()),
        (Some(_), None) => {
            return Err(
                "no line on what counting takes, so how many vCPUs it had is unknown".to_owned(),
            );
        }
        (Some((from, to)), Some(counting)) => {
            let at = |sum: &&Sum| sum.all / counting.vcpus / 1000.0;
            let mut part = sums.iter().filter(|sum| (from..=to).contains(&at(sum)));
            match (part.next(), part.next_back()) {
                (Some(first), Some(last)) => (first.clone(), last.clone()),
                _ => return Err(format!("no two sums from {from} to {to} s")),
            }
        }
    };
    let mut text = told(&from, &to);
    // What the host says beside it.
    for line in log.lines().filter(|line| line.starts_with("KVM: ")) {
        let _ = writeln!(text, "{line}");
    }
    Ok(text)
}

/// Whether time that went to this is translated code's.
fn is_code(name: &str) -> bool {
    name.starts_with("translated code of ")
}

/// Whether the vCPU had nothing to do. A `wfi` is the way there and back.
fn is_asleep(name: &str) -> bool {
    matches!(name, "- asleep" | "- watching for work")
}

/// The table, of what lies between the two.
fn told(from: &Sum, to: &Sum) -> String {
    let mut lines: Vec<(&str, f64, f64)> = Vec::new();
    for (name, &(times, milliseconds)) in &to.lines {
        let before = from.lines.get(name).copied().unwrap_or_default();
        lines.push((name, times - before.0, milliseconds - before.1));
    }
    lines.sort_by(|a, b| b.2.total_cmp(&a.2));
    let total = |wanted: &dyn Fn(&str) -> bool| -> f64 {
        let of = lines.iter().filter(|line| wanted(line.0));
        of.fold(0.0, |sum, line| sum + line.2)
    };
    let asleep = total(&is_asleep);
    let awake = total(&|name| !is_asleep(name));
    let share = |milliseconds: f64| milliseconds * 100.0 / awake;

    let mut text = String::new();
    // Writing to a string does not fail.
    let mut say = |line: String| {
        let _ = writeln!(text, "{line}");
    };
    say(format!(
        "{:.2} s awake and {:.2} s asleep, on all vCPUs together",
        awake / 1000.0,
        asleep / 1000.0
    ));
    say(String::new());
    say("| | Share of time awake | Times | ns each |".to_owned());
    say("|---|--:|--:|--:|".to_owned());
    let row = |name: &str, times: f64, milliseconds: f64| {
        let each = milliseconds * 1e6 / times.max(1.0);
        let name = name.trim_start_matches("- ");
        format!(
            "| {name} | {:.1} % | {times:.0} | {each:.0} |",
            share(milliseconds)
        )
    };
    for &(name, times, milliseconds) in lines.iter().filter(|line| is_code(line.0)) {
        say(row(name, times, milliseconds));
    }
    let monitors = lines
        .iter()
        .filter(|line| !is_code(line.0) && !is_asleep(line.0));
    let (large, small): (Vec<_>, Vec<_>) = monitors.partition(|line| share(line.2) >= LEAST);
    for (name, times, milliseconds) in large {
        say(row(name, times, milliseconds));
    }
    let rest = small
        .iter()
        .fold((0.0, 0.0), |sum, line| (sum.0 + line.1, sum.1 + line.2));
    say(row(
        &format!("{} others, together", small.len()),
        rest.0,
        rest.1,
    ));
    let monitor = awake - total(&is_code);
    let waits = total(&|name| name.starts_with("- waiting for "));
    say(format!(
        "| **The monitor, all lines but translated code's** | **{:.1} %** | | |",
        share(monitor)
    ));
    if to.counting.is_some() {
        say(format!(
            "| of it waiting for locks and for other vCPUs | {:.1} % | | |",
            share(waits)
        ));
    }
    say(String::new());
    let Some(Counting {
        change,
        part,
        timed,
        ..
    }) = to.counting
    else {
        say("What counting takes, this monitor did not say.".to_owned());
        return text;
    };
    let timed = timed - from.counting.map_or(0.0, |before| before.timed);
    let times = |wanted: &dyn Fn(&str) -> bool| -> f64 {
        let of = lines.iter().filter(|line| wanted(line.0));
        of.fold(0.0, |sum, line| sum + line.1)
    };
    let changes = times(&|name| !name.starts_with("- "));
    // What a wait's own counting takes is time in which there was nothing else to do.
    let is_part = |name: &str| name.starts_with("- ") && !name.starts_with("- waiting for ");
    let parts = times(&is_part) + timed;
    let took = (changes * change + parts * part) / 1e6;
    say(format!(
        "Counting took {:.1} % of the time awake, in the lines above: {change:.0} ns for each of {changes:.0} changes of the reason, {part:.0} ns for each of {parts:.0} parts.",
        share(took)
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::{of, of_each, sums};

    const LOG: &str = "\
rootstock: counts: 10000 ms on all vCPUs together, 9 MiB of heap left
rootstock: counts:  50.00 %       1000 times  5000000 ns  - asleep
rootstock: counts:  40.00 %       1000 times  4000000 ns  translated code of EL0
rootstock: counts:  10.00 %       1000 times  1000000 ns  link
rootstock: counts: counting takes 20000 ps for each change of the reason and 10000 ps for each part, 0 instructions timed, 2 vCPUs
rootstock: counts: with its parts  20.00 %       1000 times  2000000 ns  link
rootstock: counts: 30000 ms on all vCPUs together, 9 MiB of heap left
rootstock: counts:  40.00 %       2000 times  6000000 ns  translated code of EL0
rootstock: counts:  26.67 %    2000000 times     4000 ns  link
rootstock: counts:  16.67 %       1000 times  5000000 ns  - asleep
rootstock: counts:   3.33 %       1000 times  1000000 ns  - watching for work
rootstock: counts:  16.67 %    1000000 times     5000 ns  - waiting for a lock
rootstock: counts: counting takes 20000 ps for each change of the reason and 10000 ps for each part, 500000 instructions timed, 2 vCPUs
rootstock: counts: of it   1.00 %       1000 times     1000 ns  f8000000 Store";

    #[test]
    fn a_line_that_is_a_part_of_others_is_not_added_to_them() {
        let sums = sums(LOG);
        assert_eq!(sums.len(), 2);
        assert_eq!([sums[0].lines.len(), sums[1].lines.len()], [3, 5]);
    }

    #[test]
    fn the_time_between_two_sums_is_shared_without_sleep() {
        let text = of(LOG, Some((0.0, 60.0))).unwrap();
        // 8 s of code, 7 of links, 5 of waiting.
        assert!(
            text.starts_with("20.00 s awake and 1.00 s asleep"),
            "{text}"
        );
        assert!(
            text.contains("| translated code of EL0 | 40.0 % | 1000 |"),
            "{text}"
        );
        assert!(text.contains("| link | 35.0 % |"), "{text}");
        assert!(text.contains("| waiting for a lock | 25.0 % |"), "{text}");
        assert!(text.contains("translated code's** | **60.0 %**"), "{text}");
        // 2 million changes of 20 ns, and half a million instructions of 10.
        assert!(
            text.contains("Counting took 0.2 % of the time awake"),
            "{text}"
        );
    }

    #[test]
    fn without_a_time_it_is_the_longest_sum() {
        let text = of(LOG, None).unwrap();
        assert!(
            text.starts_with("25.00 s awake and 6.00 s asleep"),
            "{text}"
        );
        assert!(of("nothing", None).is_err());
    }

    #[test]
    fn each_programs_run_has_its_own() {
        let two = format!(
            "awk, first start: 9 ms, load 1\n{LOG}\nawk, second start: 8 ms, load 1\n{LOG}"
        );
        let two = two.replace("f8000000 Store", "f8000000 Store\nKVM: 7 exits a second");
        let text = of_each(&two, None).unwrap();
        assert_eq!(text.matches("25.00 s awake").count(), 2, "{text}");
        assert!(text.starts_with("awk, first start"), "{text}");
        assert_eq!(text.matches("KVM: 7 exits a second").count(), 2, "{text}");
    }
}
