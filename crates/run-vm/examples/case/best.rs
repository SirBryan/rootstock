//! The best that each part of a case ever took. A comparison with the last release says once that something got slow, and never again.
//!
//! The list is `best.txt`, whose head says who changes it.

/// So many times the best is a fault, on whatever CPU: the same part differs by less from one of GitHub's machines to the next.
const FAR: f64 = 3.0;

/// The kept times of a case: `CASE | PART | TIME ns`, one to a line. Those that begin with `#` are the head.
pub(crate) fn of<'a>(list: &'a str, case: &str) -> Vec<(&'a str, f64)> {
    let row = |line: &'a str| {
        let mut columns = line.split(" | ");
        let its = columns.next()? == case;
        let (part, time) = (columns.next()?, columns.next()?);
        its.then_some((part, time.strip_suffix(" ns")?.parse().ok()?))
    };
    list.lines().filter_map(row).collect()
}

/// What became of the parts of a case, `took` with the middle time of each: a word, the part, and the rest of the line. The word is `over` where somebody
/// has to look, as also for a part that has a time in the list and none now, or a new name would end the watch.
pub(crate) fn beside(best: &[(&str, f64)], took: &[(&str, f64)]) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    for &(part, time) in took {
        let kept = best.iter().find(|(known, _)| *known == part);
        lines.push(match kept {
            Some(&(_, best)) => {
                let word = if time > FAR * best { "over" } else { "took" };
                let by = time / best;
                (
                    word,
                    format!("{part} | {time:.1} ns | x{by:.2} of the best, {best:.1} ns"),
                )
            }
            None => ("took", format!("{part} | {time:.1} ns | no best yet")),
        });
    }
    for (part, best) in best {
        if !took.iter().any(|(name, _)| name == part) {
            lines.push((
                "over",
                format!("{part} | not measured | the best is {best:.1} ns"),
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use bare::CASES;

    use super::*;

    const LIST: &str = "one | a | 10 ns\none | b: 4 | 2.5 ns\ntwo | a | 7 ns\n";

    #[test]
    fn a_part_that_takes_a_multiple_of_its_best_is_named_however_long_it_has_been_so() {
        let best = of(LIST, "one");
        assert_eq!(best, [("a", 10.0), ("b: 4", 2.5)]);
        let words = |took: &[_]| -> Vec<_> {
            let lines = beside(&best, took);
            lines.into_iter().map(|(word, _)| word).collect()
        };
        assert_eq!(words(&[("a", 14.0), ("b: 4", 1.0)]), ["took", "took"]);
        assert_eq!(words(&[("a", 14.0), ("b: 4", 900.0)]), ["took", "over"]);
        assert_eq!(
            words(&[("a", 14.0), ("new", 9.0)]),
            ["took", "took", "over"]
        );
    }

    #[test]
    fn each_line_of_the_list_is_a_part_of_a_case_that_there_is() {
        let is_row = |line: &&str| !line.starts_with('#');
        for line in include_str!("best.txt").lines().filter(is_row) {
            let case = line.split(" | ").next().unwrap_or_default();
            assert!(CASES.iter().any(|known| known.name == case), "{line}");
            assert!(
                of(line, case).iter().all(|&(_, time)| time > 0.0) && of(line, case).len() == 1,
                "{line}"
            );
        }
    }
}
