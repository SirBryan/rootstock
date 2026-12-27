//! Threads that take turns: one runs, and at each step whoever chooses says who goes on.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError};
use std::vec::Vec;

/// More steps than any history takes, unless everyone waits for each other.
const MOST: usize = 200_000;
pub(crate) const EVERYBODY_WAITS: &str = "everybody waits";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Is {
    Ready,
    /// It has asked for others to run first: what it waits for is not there.
    Waiting,
    Done,
}

/// Who goes on.
pub(crate) enum Choice {
    /// By random numbers: one of `one_in` steps goes to another vCPU, and one of `naps` has a vCPU stop there for as
    /// long as the others get some way. A fault that takes two or three such stops is found by that, and hardly ever by
    /// switches alone.
    Seed { state: u64, one_in: u64, naps: u64 },
    /// By number, where there is a choice; none of those from there on.
    Given(Vec<Pick>),
    /// From where one says [`start`] on: who goes on, and for how many steps, or until it waits.
    Plan(VecDeque<(usize, usize)>),
}

/// A choice that was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pick {
    /// The number of the step.
    pub(crate) at: usize,
    /// Who went on instead of who was running.
    pub(crate) to: usize,
}

struct State {
    now: usize,
    is: Vec<Is>,
    choice: Choice,
    steps: usize,
    /// For each step at which others were ready, which these were: the choices not taken.
    others: Vec<(usize, u8)>,
    /// The step until which each stands still, unless nobody else can go on.
    naps: Vec<usize>,
    /// The steps of [`Choice::Plan`] count.
    started: bool,
    failed: bool,
}

pub(crate) struct Turns {
    state: Mutex<State>,
    wakes: Vec<Condvar>,
}

thread_local! {
    static OWN: RefCell<Option<(usize, Arc<Turns>)>> = const { RefCell::new(None) };
}

/// The thread is about to do what others may see, or to see what they did.
pub(crate) fn step() {
    ask(false);
}

/// It can't go on before another one has done something.
pub(crate) fn wait() {
    ask(true);
}

/// The plan begins.
pub(crate) fn start() {
    if let Some((_, turns)) = OWN.with_borrow(|own| own.clone()) {
        turns.lock().started = true;
    }
}

fn ask(waits: bool) {
    // None of its own steps while a history has failed: its locks open as it unwinds.
    if std::thread::panicking() {
        return;
    }
    let own = OWN.with_borrow(|own| own.clone());
    if let Some((me, turns)) = own {
        turns.step(me, waits);
    }
}

/// Those that panic here do so again where they were started, and it is said there.
fn say_nothing_of_these() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            if OWN.with_borrow(Option::is_none) {
                hook(panic);
            }
        }));
    });
}

/// What [`run`] tells of a history that went through.
pub(crate) struct Ran {
    pub(crate) others: Vec<(usize, u8)>,
}

/// Runs the threads in the order that `choice` says, or panics as the first one that did.
pub(crate) fn run(choice: Choice, threads: Vec<Box<dyn FnOnce() + Send + '_>>) -> Ran {
    say_nothing_of_these();
    let count = threads.len();
    let turns = Arc::new(Turns {
        state: Mutex::new(State {
            now: 0,
            is: vec![Is::Ready; count],
            choice,
            steps: 0,
            others: Vec::new(),
            naps: vec![0; count],
            started: false,
            failed: false,
        }),
        wakes: (0..count).map(|_| Condvar::new()).collect(),
    });
    let mut why = None;
    std::thread::scope(|scope| {
        let running: Vec<_> = (0..)
            .zip(threads)
            .map(|(me, thread)| {
                let turns = Arc::clone(&turns);
                scope.spawn(move || {
                    turns.first(me);
                    OWN.set(Some((me, Arc::clone(&turns))));
                    let went = catch_unwind(AssertUnwindSafe(thread));
                    OWN.set(None);
                    turns.done(me, went.is_err());
                    went
                })
            })
            .collect();
        for thread in running {
            if let Ok(Err(panic)) = thread.join() {
                // Those that were only stopped say nothing.
                if panic.downcast_ref::<Stopped>().is_none() {
                    why = Some(panic);
                }
            }
        }
    });
    if let Some(why) = why {
        resume_unwind(why);
    }
    let mut state = turns.lock();
    Ran {
        others: core::mem::take(&mut state.others),
    }
}

/// Another thread has failed.
struct Stopped;

impl Turns {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for the thread's first turn.
    fn first(&self, me: usize) {
        drop(self.until(me, self.lock()));
    }

    fn until<'a>(&'a self, me: usize, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let on = |state: &mut State| state.now != me && !state.failed;
        self.wakes[me]
            .wait_while(state, on)
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn step(&self, me: usize, waits: bool) {
        let mut state = self.lock();
        if !state.failed {
            state.steps += 1;
            assert!(state.steps < MOST, "{EVERYBODY_WAITS}");
            let at = state.steps;
            state.is[me] = if waits { Is::Waiting } else { Is::Ready };
            if !waits {
                // Whatever the others wait for may be there now.
                for is in state.is.iter_mut().filter(|is| **is == Is::Waiting) {
                    *is = Is::Ready;
                }
            }
            let to = state.next(at, me, waits);
            if to == me {
                return;
            }
            state.now = to;
            self.wakes[to].notify_one();
            state = self.until(me, state);
        }
        if state.failed {
            drop(state);
            resume_unwind(Box::new(Stopped));
        }
    }

    fn done(&self, me: usize, failed: bool) {
        let mut state = self.lock();
        state.is[me] = Is::Done;
        if failed {
            state.failed = true;
            self.wakes.iter().for_each(Condvar::notify_all);
            return;
        }
        for is in state.is.iter_mut().filter(|is| **is == Is::Waiting) {
            *is = Is::Ready;
        }
        state.steps += 1;
        let at = state.steps;
        let to = state.next(at, me, true);
        state.now = to;
        self.wakes[to].notify_one();
    }
}

impl State {
    /// Who goes on at the step `at`, where `me` can or `must` not.
    fn next(&mut self, at: usize, me: usize, must: bool) -> usize {
        if self.started
            && let Choice::Plan(plan) = &mut self.choice
            && let Some(first) = plan.front_mut()
        {
            first.1 = first.1.saturating_sub(1);
            if first.1 != 0 && !must {
                return me;
            }
            plan.pop_front();
            while let Some(&(to, _)) = plan.front() {
                if self.is[to] != Is::Done {
                    return to;
                }
                plan.pop_front();
            }
        }
        let count = self.is.len();
        let after = (me + 1..count).chain(0..me);
        let ready: Vec<usize> = after.clone().filter(|&n| self.is[n] == Is::Ready).collect();
        let awake: Vec<usize> = ready
            .iter()
            .copied()
            .filter(|&n| self.naps[n] <= at)
            .collect();
        if must {
            // Round and round, or else with those that wait, as one of them has to find what it waits for.
            let first = awake.first().or(ready.first()).copied();
            let waiting = || after.clone().find(|&n| self.is[n] == Is::Waiting);
            let to = first.or_else(waiting).unwrap_or(me);
            self.naps[to] = 0;
            return to;
        }
        if ready.is_empty() {
            return me;
        }
        let these = ready.iter().fold(0, |these, n| these | 1 << n);
        match &mut self.choice {
            Choice::Seed {
                state,
                one_in,
                naps,
            } => {
                *state ^= *state << 13;
                *state ^= *state >> 7;
                *state ^= *state << 17;
                let random = *state >> 11;
                let napping = *naps != 0 && (random >> 20).is_multiple_of(*naps);
                if awake.is_empty() || !random.is_multiple_of(*one_in) && !napping {
                    return me;
                }
                if napping {
                    self.naps[me] = at + [10, 30, 100, 1000][(random >> 40) as usize % 4];
                }
                awake[(random / *one_in) as usize % awake.len()]
            }
            Choice::Given(picks) => {
                self.others.push((at, these));
                let pick = picks.iter().find(|pick| pick.at == at);
                pick.map_or(me, |pick| pick.to)
            }
            Choice::Plan(_) => me,
        }
    }
}

/// Runs a history in every order that has at most `most` switches which nobody had to make. Says how many orders
/// these were.
pub(crate) fn every(most: usize, run: impl Fn(Vec<Pick>) -> Ran) -> usize {
    let mut open = vec![Vec::new()];
    let mut orders = 0;
    while let Some(picks) = open.pop() {
        let ran = run(picks.clone());
        orders += 1;
        if picks.len() == most {
            continue;
        }
        let last = picks.last().map_or(0, |pick: &Pick| pick.at);
        for (at, others) in ran.others.into_iter().filter(|&(at, _)| at > last) {
            for to in (0..8).filter(|to| others >> to & 1 != 0) {
                let mut picks = picks.clone();
                picks.push(Pick { at, to });
                open.push(picks);
            }
        }
    }
    orders
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use super::*;

    /// Two threads add 1 each, by a load and a store with a step between them.
    fn adds(choice: Choice) -> (Ran, u32) {
        let sum = AtomicU32::new(0);
        let add = || {
            step();
            let before = sum.load(Relaxed);
            step();
            sum.store(before + 1, Relaxed);
        };
        let ran = run(choice, vec![Box::new(add), Box::new(add)]);
        (ran, sum.into_inner())
    }

    #[test]
    fn every_order_is_tried_and_a_fault_of_order_found() {
        let lost = std::cell::Cell::new(0);
        for (most, expected) in [(0, false), (1, true)] {
            every(most, |picks| {
                let (ran, sum) = adds(Choice::Given(picks));
                lost.set(lost.get() + u32::from(sum == 1));
                ran
            });
            assert_eq!(lost.get() != 0, expected, "{most} switches");
        }
        let seeds = 1..200;
        let by_seed = |state| {
            adds(Choice::Seed {
                state,
                one_in: 2,
                naps: 0,
            })
            .1
        };
        assert!(seeds.map(by_seed).any(|sum| sum == 1));
    }
}
