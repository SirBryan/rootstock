//! Some instructions as a region of their own, for the optimizer.

use alloc::boxed::Box;
use alloc::vec::Vec;

use a64::Inst;

use super::{ALL, Jump, Kind, Pair, Places, Region, Step, Stretches};

impl Region {
    /// Some instructions one after the other by themselves, none of them a branch. `live`: the flags that are read behind them.
    pub(crate) fn of_some(word: u32, some: &[Inst], mut live: u8) -> Region {
        let mut places = Box::<Places>::default();
        let steps = (word..).zip(some).map(|(at, &inst)| {
            places.words.add(at);
            Step {
                word: at,
                inst,
                leader: at == word,
                live: ALL,
                needs: ALL,
                uses: inst.uses(),
                defs: inst.defs(),
                next: at != word + some.len() as u32 - 1,
                kind: Kind::Next,
                jump: Jump::NEVER,
                switch: None,
                open: false,
                aside: false,
                went: 0,
                follows: false,
                turns: 0,
                pair: Pair::No,
            }
        });
        let mut steps: Vec<Step> = steps.collect();
        places.number();
        for step in steps.iter_mut().rev() {
            step.live = live;
            live = step.uses.nzcv | live & !step.defs.nzcv;
            step.needs = live;
        }
        let mut stretches = Stretches::default();
        stretches.find(&steps);
        Region {
            entry: 0,
            goes_back: false,
            leaves: false,
            steps,
            switches: Vec::new(),
            pointers: Vec::new(),
            rounds: None,
            places,
            stretches,
        }
    }
}
