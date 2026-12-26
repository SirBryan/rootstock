//! One program in several places, by turns: directly after each other, on whichever cores have the least to do then.
//! What compares two places is the share of two times of one turn, as what else the machine does changes more slowly
//! than that, and of all turns the middle one. Of short programs there are more turns, and those count in which others did
//! the least on these cores.

use std::env;
use std::fs::File;
use std::io::Write;
use std::time::{Duration, Instant};

use crate::quiet::{Memory, Middle, go_to_quiet_cores, on_cpu};

/// A native time that differs by more than this between the turns makes its row doubtful.
const DOUBTFUL: f64 = 0.1;

/// What one run took.
pub(crate) struct Took {
    /// The nanoseconds that count.
    pub(crate) nanoseconds: f64,
    /// Those by the clock.
    pub(crate) passed: f64,
    /// What it wrote, or stands for it: the same in all places.
    pub(crate) output: String,
}

/// Hears when a program begins and ends in a machine, and how long the machine ran between the two.
#[derive(Default)]
pub(crate) struct Stopwatch {
    begun: Option<(Instant, u64)>,
    took: Option<(u64, u128)>,
}

impl Stopwatch {
    /// `process`: the machine's, if it isn't this one.
    pub(crate) fn hear(&mut self, line: &str, process: Option<u32>) {
        let line = line.trim();
        if line.starts_with("begin ") {
            self.begun = Some((Instant::now(), on_cpu(process)));
        } else if line.starts_with("end ")
            && let Some((when, before)) = self.begun
        {
            self.took = Some((on_cpu(process) - before, when.elapsed().as_nanos()));
        }
    }

    /// Of the last program. `console` is all that the machine wrote.
    pub(crate) fn of(self, console: &str) -> Result<Took, String> {
        let took = ended(console)?;
        let measured = self.took.ok_or("nobody heard it end")?;
        Ok(Took {
            nanoseconds: measured.0 as f64,
            passed: measured.1 as f64,
            output: took.output,
        })
    }
}

/// The last line `time NAME NANOSECONDS OF_THEM_ON_A_CPU STATUS OUTPUT`. The status is to be 0.
pub(crate) fn ended(text: &str) -> Result<Took, String> {
    let line = |line: &'_ str| line.trim().starts_with("time ");
    let line = text.lines().rfind(|text| line(text));
    let line = line.ok_or_else(|| format!("no program ended\n{text}"))?;
    let number = |word: &str| word.parse::<f64>().map_err(|_| line.to_owned());
    match line.trim().split(' ').collect::<Vec<_>>()[..] {
        [_, _, passed, on_cpu, "0", output] => Ok(Took {
            nanoseconds: number(on_cpu)?,
            passed: number(passed)?,
            output: output.to_owned(),
        }),
        _ => Err(format!("it failed: {line}\n{text}")),
    }
}

/// A program, and what it took in each place, turn by turn. The first place is this machine.
pub(crate) struct Row<'a> {
    pub(crate) name: &'a str,
    /// A turn counts in which others had more of its cores than was allowed.
    crowded: bool,
    turns: Vec<Turn>,
}

/// What a program took in each place.
struct Turn {
    took: Vec<Option<Took>>,
    /// The part of its cores' time that other programs had meanwhile.
    others: f64,
}

impl Row<'_> {
    /// Nanoseconds in a place, without a number if there is no such place here.
    pub(crate) fn time(&self, place: usize) -> Middle {
        let times = self
            .turns
            .iter()
            .filter_map(|turn| turn.took[place].as_ref());
        Middle::of(times.map(|took| took.nanoseconds).collect())
    }

    /// How often `time` of the second place goes into that of the first.
    pub(crate) fn times(&self, [of, into]: [usize; 2], time: fn(&Took) -> f64) -> Middle {
        let shares = self.turns.iter().filter_map(|turn| {
            let [of, into] = [turn.took[of].as_ref()?, turn.took[into].as_ref()?].map(time);
            Some(into / of)
        });
        Middle::of(shares.collect())
    }

    /// The most that others had of its cores in a turn, how far the native times are apart, and whether that is too much.
    pub(crate) fn doubt(&self) -> String {
        let spread = self.time(0).spread();
        let doubtful = if spread > DOUBTFUL || self.crowded {
            " doubtful"
        } else {
            ""
        };
        let others = self.turns.iter().map(|turn| turn.others * 100.0);
        let most = others.fold(0.0, f64::max);
        format!("{most:3.0} % {:4.0} %{doubtful}", spread * 100.0)
    }
}

/// In the environment: per cent of a program's cores that others may have in a turn, for a machine that is kept free.
/// A turn with more is left out and done again, or its row marked if there were too many.
const OTHERS_MOST: &str = "ROOTSTOCK_OTHERS_MOST";

/// So many turns are left out in all.
const LEFT_OUT: u32 = 20;

fn limit() -> Result<f64, String> {
    let Some(limit) = env::var_os(OTHERS_MOST) else {
        return Ok(f64::INFINITY);
    };
    let number = limit.to_str().and_then(|limit| limit.parse::<f64>().ok());
    let number = number.ok_or_else(|| format!("{OTHERS_MOST} is {}", limit.display()))?;
    Ok(number / 100.0)
}

/// In the environment: a file that gets a line for each start, of what the host's memory was like for it.
const STARTS: &str = "ROOTSTOCK_STARTS";

/// No turn begins after this long, once there are enough.
const LONGEST: Duration = Duration::from_secs(7 * 60);

/// Runs each program in each place, at most `turns` times, of which `count` count. `run` gets its name and the number of the place, and `cores` says
/// how many cores the program needs.
pub(crate) fn in_turns<'a>(
    names: &[&'a str],
    places: &[&str],
    [count, turns]: [usize; 2],
    cores: impl Fn(&str) -> usize,
    run: impl Fn(&str, usize) -> Result<Option<Took>, String>,
) -> Result<Vec<Row<'a>>, String> {
    let limit = limit()?;
    let mut notes = match env::var_os(STARTS) {
        Some(path) => {
            let file = File::options().create(true).append(true).open(path);
            Some(file.map_err(|error| format!("{STARTS}: {error}"))?)
        }
        None => None,
    };
    let mut rows: Vec<Row<'a>> = names
        .iter()
        .map(|name| Row {
            name,
            crowded: false,
            turns: Vec::new(),
        })
        .collect();
    let began = Instant::now();
    let mut left_out = 0;
    for turn in 0..turns {
        if turn >= count && began.elapsed() > LONGEST {
            break;
        }
        for row in &mut rows {
            let name = row.name;
            let (took, others) = loop {
                let others = go_to_quiet_cores(cores(name));
                let mut took_here: Vec<Option<Took>> = Vec::new();
                for (number, place) in places.iter().enumerate() {
                    let before = notes.as_ref().map(|_| Memory::now());
                    let took =
                        run(name, number).map_err(|why| format!("{name}, {place}: {why}"))?;
                    if let (Some(notes), Some(before), Some(_)) = (&mut notes, before, &took) {
                        let since = Memory::now().since(&before);
                        let written = writeln!(notes, "{turn} {name}, {place}: {since}");
                        written.map_err(|error| format!("{STARTS}: {error}"))?;
                    }
                    // The very first is from here.
                    let first = row
                        .turns
                        .first()
                        .map_or(&took_here, |turn| &turn.took)
                        .first();
                    if let (Some(took), Some(Some(first))) = (&took, first)
                        && took.output != first.output
                    {
                        return Err(format!("WRONG: {name} wrote something else, {place}"));
                    }
                    took_here.push(took);
                }
                let others = others.share();
                if others <= limit || left_out == LEFT_OUT {
                    break (took_here, others);
                }
                left_out += 1;
                let part = others * 100.0;
                println!("left out: turn {turn} of {name}, others had {part:.1} % of its cores");
            };
            row.turns.push(Turn { took, others });
        }
    }
    for row in &mut rows {
        row.turns.sort_by(|a, b| a.others.total_cmp(&b.others));
        row.turns.truncate(count);
        row.crowded = row.turns.iter().any(|turn| turn.others > limit);
    }
    Ok(rows)
}

/// What there is no number of is `-`.
pub(crate) fn some(number: f64, how: impl FnOnce(f64) -> String) -> String {
    if number.is_nan() {
        "-".to_owned()
    } else {
        how(number)
    }
}

/// The middle time, and the least, in units of so many nanoseconds.
pub(crate) fn with_least(time: Middle, unit: f64) -> String {
    some(time.middle, |middle| {
        format!("{:.0} ({:.0})", middle / unit, time.least / unit)
    })
}

/// The middle one, and the least and the most.
pub(crate) fn between(middle: Middle, digits: usize) -> String {
    some(middle.middle, |number| {
        let ends = if number < 10.0 { 1 } else { 0 };
        format!(
            "{number:.digits$} ({:.ends$}-{:.ends$})",
            middle.least, middle.most
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{Stopwatch, Took, between, ended, in_turns};
    use std::cell::Cell;

    fn took(nanoseconds: f64, output: &str) -> Took {
        Took {
            nanoseconds,
            passed: 0.0,
            output: output.to_owned(),
        }
    }

    #[test]
    fn places_are_compared_within_a_turn() {
        // The machine is twice as slow in every other turn, for all places alike.
        let turn = Cell::new(0);
        let run = |_: &str, place: usize| {
            turn.set(turn.get() + usize::from(place == 0));
            let slow = if turn.get() % 2 == 0 { 2.0 } else { 1.0 };
            let time = [100.0, 0.0, 250.0][place] * slow;
            Ok((place != 1).then(|| took(time, "same")))
        };
        let rows = in_turns(&["a"], &["here", "nowhere", "there"], [3, 3], |_| 1, run);
        let Ok([row]) = rows.as_deref() else {
            panic!("one row");
        };
        let share = row.times([0, 2], |took| took.nanoseconds);
        assert_eq!((share.least, share.middle, share.most), (2.5, 2.5, 2.5));
        assert_eq!(between(share, 1), "2.5 (2.5-2.5)");
        assert_eq!(between(row.times([1, 2], |took| took.nanoseconds), 1), "-");
        assert!(row.doubt().ends_with(" 100 % doubtful"));
    }

    #[test]
    fn another_output_in_another_place_is_an_error() {
        let run = |_: &str, place: usize| Ok(Some(took(1.0, ["right", "wrong"][place])));
        let rows = in_turns(&["a"], &["here", "there"], [1, 1], |_| 1, run);
        assert!(rows.is_err_and(|why| why.starts_with("WRONG: a") && why.ends_with("there")));
    }

    #[test]
    fn a_stopwatch_has_the_last_program_that_ended() {
        let console = "begin a\nend a\ntime a 5 4 0 x\nbegin a\r\nend a\r\ntime a 3 2 0 y\r\n";
        let mut watch = Stopwatch::default();
        console.lines().for_each(|line| watch.hear(line, None));
        assert!(watch.of(console).is_ok_and(|took| took.output == "y"));
        assert!(ended(console).is_ok_and(|took| took.nanoseconds == 2.0 && took.passed == 3.0));
        assert!(ended("begin a\ntime a 5 4 256 x\n").is_err());
        assert!(Stopwatch::default().of(console).is_err());
    }
}
