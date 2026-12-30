//! How much of what goes to make room is wanted again soon, and why that had gone: whoever chose it chose wrong. One unit of a thousand is watched, so it costs
//! next to nothing, and the monitor of every user can say it.

use alloc::vec::Vec;

use crate::{Key, level};

/// Why a unit went to make room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Went {
    /// Nobody had used its page for longest.
    Oldest,
    /// It lay where one was to lie that needed a long piece.
    InTheWay,
    /// Only something of its own lay there, as a block of its gates.
    ByBlock,
}

/// Of so many that went, so many came again soon: of those that nobody had used for longest, that lay in the way of another, and of which only a
/// block did.
pub type Soon = [[u64; 2]; 3];

/// Cycles of the CPU's clock: some 7 to 17 s.
const SOON: u64 = 1 << 35;
/// One of so many units is watched, and each where that is worth what it takes.
const EACH: u64 = if cfg!(feature = "counts") { 1 } else { 1 << 10 };
/// And so many at once, by their names. In the fastest seconds that were seen, 85,000 went in one.
const MOST: usize = if cfg!(feature = "counts") {
    1 << 16
} else {
    1 << 10
};

struct Watched {
    name: u64,
    at: u64,
    went: Went,
}

pub(crate) struct Watch {
    /// None, as long as none has gone.
    all: Vec<Option<Watched>>,
    pub(crate) soon: Soon,
}

impl Watch {
    pub(crate) const fn new() -> Watch {
        Watch {
            all: Vec::new(),
            soon: [[0; 2]; 3],
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.all.capacity() * size_of::<Option<Watched>>()
    }

    /// What a unit is told by that begins at this word of a page, if it's watched, and its place here.
    fn name(key: &Key, word: u32) -> Option<(u64, usize)> {
        let its = [key.frame, key.va_page, level(key.ctx) as u64, word.into()];
        let name = its.iter().fold(0_u64, |all, its| {
            let mixed = (all ^ its).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            mixed ^ (mixed >> 32)
        });
        let is_watched = name.is_multiple_of(EACH);
        is_watched.then_some((name, (name / EACH) as usize % MOST))
    }

    pub(crate) fn goes(&mut self, key: &Key, word: u32, went: Went, at: u64) {
        let Some((name, place)) = Watch::name(key, word) else {
            return;
        };
        if self.all.is_empty() && self.all.try_reserve_exact(MOST).is_ok() {
            self.all.resize_with(MOST, || None);
        }
        if let Some(watched) = self.all.get_mut(place) {
            self.soon[went as usize][0] += 1;
            *watched = Some(Watched { name, at, went });
        }
    }

    pub(crate) fn comes(&mut self, key: &Key, word: u32, now: u64) {
        if self.all.is_empty() {
            return;
        }
        let its = Watch::name(key, word)
            .and_then(|(name, place)| self.all[place].take_if(|its| its.name == name));
        if let Some(its) = its
            && now.wrapping_sub(its.at) < SOON
        {
            self.soon[its.went as usize][1] += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::key;

    #[test]
    fn what_comes_again_soon_is_counted_by_why_it_went() {
        let mut watch = Watch::new();
        let units =
            || (0..100_u64).flat_map(|n| (0..EACH as u32).map(move |word| (key(n, n << 20), word)));
        for (key, word) in units() {
            watch.comes(&key, word, 0);
            watch.goes(&key, word, Went::Oldest, 1);
        }
        for (key, word) in units() {
            watch.comes(&key, word, SOON + 1);
            watch.goes(&key, word, Went::ByBlock, SOON + 1);
        }
        // Half of them come again in time, and once each.
        for (key, word) in units().filter(|(key, _)| key.frame % 2 == 0) {
            watch.comes(&key, word, SOON + 100);
            watch.comes(&key, word, SOON + 101);
        }
        let [oldest, in_the_way, by_block] = watch.soon;
        assert_eq!((oldest[1], in_the_way), (0, [0, 0]));
        assert_eq!(oldest[0], by_block[0]);
        assert!((60..150).contains(&oldest[0]), "{oldest:?}");
        // A few had the place of another.
        let half = by_block[0] / 2;
        assert!(by_block[1].abs_diff(half) <= half / 3, "{by_block:?}");
    }
}
