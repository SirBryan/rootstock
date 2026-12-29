//! Whether one monitor is slower than another, by times taken round by round on a host whose speed changes all the time.

/// By how much a part has to differ.
const APART: f64 = 1.05;

/// Of the times of one part in the same rounds: by what `its` are more than `others`, the middle of the rounds, and in how many they are more.
/// Nothing if a round lacks one, or has no time for it, as for what other vCPUs do where there are none.
pub(crate) fn against(its: &[f64], others: &[f64], rounds: usize) -> Option<(f64, usize)> {
    let has_all = |times: &[f64]| times.len() == rounds && times.iter().all(|&time| time > 0.0);
    if rounds == 0 || !has_all(its) || !has_all(others) {
        return None;
    }
    let mut by: Vec<_> = its.iter().zip(others).map(|(a, b)| a / b).collect();
    by.sort_by(f64::total_cmp);
    let more = by.iter().filter(|&&by| by > 1.0).count();
    Some((by[rounds / 2], more))
}

/// `all` has what [`against`] says beside each place of the monitor that it is compared with: one that is given twice differs from itself by what
/// the host does. It has to be over 5 % beside each, and in 4 of 5 rounds.
pub(crate) fn word(all: &[(f64, usize)], rounds: usize) -> &'static str {
    let most = |rounds_so: usize| rounds_so * 5 >= rounds * 4;
    if all.iter().all(|&(by, more)| by > APART && most(more)) {
        "slower"
    } else if all
        .iter()
        .all(|&(by, more)| by * APART < 1.0 && most(rounds - more))
    {
        "faster"
    } else {
        "same"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_is_slower_only_if_it_is_so_in_most_rounds_and_beside_each_control() {
        // The host is three times as slow in the last rounds.
        let first = [100.0, 101.0, 100.0, 300.0, 303.0];
        let slow = [118.0, 118.0, 99.0, 354.0, 360.0];
        let one = against(&slow, &first, 5).expect("as many rounds");
        assert_eq!(one.1, 4);
        assert_eq!(word(&[one], 5), "slower");
        assert_eq!(
            word(&[one, (1.02, 5)], 5),
            "same",
            "the control was slow as well"
        );
        assert_eq!(word(&[(1.3, 3)], 5), "same", "in three rounds of five");
        let other_way = against(&first, &slow, 5).expect("as many rounds");
        assert_eq!(word(&[other_way], 5), "faster");
        assert_eq!(against(&slow[1..], &first, 5), None, "a round lacks it");
        assert_eq!(against(&[0.0; 5], &[0.0; 5], 5), None, "it took no time");
    }
}
