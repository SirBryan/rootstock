//! What the vCPUs of [`pages`](super) do, with the steps that each of these needs, and random ones.
use std::ops::Range;
use std::time::{Duration, Instant};

use Do::{Await, Call, Code, Dsb, Ret, Room, Run, Sleep, Tell, Tlbi, Write};

use super::super::tlb::{page, table};
use super::*;

const fn root(n: u64) -> u64 {
    0x100_0000 + n * PAGE
}
const fn last(n: u64) -> u64 {
    0x200_0000 + n * PAGE
}
const fn frame(n: u64) -> u64 {
    FIRST_FRAME + n * PAGE
}

const A: Program = (1, root(0));
const B: Program = (2, root(1));
const C: Program = (3, root(2));
/// The same tables as those of [`B`], with another ASID.
const D: Program = (4, root(1));
const GLOBAL: bool = true;

/// Three programs, each with one table of the last level. The first two have the same one if `shares`. The tables' pages
/// are frames from 0, 4 and 8 on.
fn tables(shares: bool, global: bool) -> BTreeMap<u64, u64> {
    let mut words = BTreeMap::new();
    for (program, to) in [(0, 0), (1, u64::from(!shares)), (2, 2)] {
        words.insert(root(program), table(last(to)));
    }
    for n in 0..3 * PAGES {
        words.insert(last(n / PAGES) + n % PAGES * 8, page(frame(n), global));
    }
    words
}

const fn alone(words: BTreeMap<u64, u64>, cpus: Vec<(Program, Vec<Do>)>) -> History {
    History {
        words,
        cpus,
        runs: false,
    }
}

/// The same with a mark for each run of pages.
fn in_runs(all: Vec<(&'static str, History)>) -> Vec<(&'static str, History)> {
    let one = |(name, history)| {
        (
            name,
            History {
                runs: true,
                ..history
            },
        )
    };
    all.into_iter().map(one).collect()
}

fn at(place: usize, asid: Option<u16>, all: bool) -> Do {
    let va = address(place);
    Tlbi(
        Drop::Page {
            va,
            asid,
            last: true,
        },
        all,
    )
}

const fn ic(n: u64) -> Do {
    Tlbi(Drop::Code(frame(n)), true)
}

/// Another page there.
const fn other(at: u64, to: u64, global: bool) -> Do {
    Write(at, page(frame(to), global))
}

/// The histories by their names.
fn named() -> Vec<(&'static str, History)> {
    let mut all = Vec::new();
    let mut add = |name, words, cpus| all.push((name, alone(words, cpus)));
    let round = [Run(0, 0), Run(1, 0), Run(0, 1)];
    let change = [other(last(0), 9, false), Dsb];
    let there = [at(0, Some(1), true), Dsb];
    add(
        "a page that is taken away",
        tables(false, false),
        vec![
            (A, [&round[..], &change, &there, &round].concat()),
            (A, [&round[..], &round, &round].concat()),
        ],
    );
    add(
        "two TLBIs for one page",
        tables(false, false),
        vec![
            (A, [&change[..], &[Tell], &there].concat()),
            (
                A,
                [&[Run(0, 0), Run(0, 1), Run(0, 0)][..], &round, &round].concat(),
            ),
            (C, [&[Await(1)], &there[..]].concat()),
        ],
    );
    add(
        "who asks again has lost its page, and returns",
        tables(false, false),
        vec![
            (C, [&change[..], &there].concat()),
            (
                A,
                vec![
                    Run(0, 0),
                    Call(1, 0),
                    Run(0, 1),
                    Run(1, 0),
                    Run(1, 0),
                    Ret,
                    Run(0, 0),
                ],
            ),
        ],
    );
    let whole = |asid| [Tlbi(Drop::Asid(asid), true), Dsb];
    add(
        "doubt while a set is looked through",
        tables(false, false),
        vec![
            (A, [&change[..], &whole(1)].concat()),
            (A, [&round[..], &round, &round].concat()),
            (
                C,
                [&[other(last(0) + 8, 10, false), Dsb][..], &whole(1)].concat(),
            ),
        ],
    );
    let turns = [
        Do::Program(B),
        Run(0, 0),
        Do::Program(C),
        Run(0, 0),
        Do::Program(A),
    ];
    for (name, drop) in [
        (
            "a set for another space during a TLBI",
            at(0, Some(1), true),
        ),
        (
            "a set for another space during a TLBI of an ASID",
            Tlbi(Drop::Asid(1), true),
        ),
    ] {
        add(
            name,
            tables(false, false),
            vec![
                (B, [&change[..], &[drop, Dsb, Run(0, 0)]].concat()),
                (A, [&round[..], &turns, &round, &turns, &round].concat()),
            ],
        );
    }
    let stays = [Run(0, 0), Run(0, 1)].repeat(12);
    // The other program runs at another address: the vCPU's one lookup table has what it had as it comes back.
    let away = [Do::Program(B), Run(2, 0), Tell];
    let its = [Run(2, 1), Run(2, 0)].repeat(4);
    let goes = [&away[..], &its, &[Do::Program(A)]].concat();
    for (name, drop) in [
        ("a switch during a TLBI", at(0, Some(1), true)),
        (
            "a switch during a TLBI of an ASID",
            Tlbi(Drop::Asid(1), true),
        ),
    ] {
        add(
            name,
            tables(false, false),
            vec![
                (C, [&[Await(1)], &change[..], &[drop, Dsb]].concat()),
                (A, [&stays[..2], &goes, &stays].concat()),
            ],
        );
    }
    // Its page is in no table any more, but in that of another program, for which the memory of its table is used again.
    let mut gives = vec![Run(0, 0), Write(last(0), 0), Dsb, at(0, Some(1), true), Dsb];
    gives.extend([Run(0, 1), Run(0, 0), Run(0, 1), Run(0, 0)]);
    gives.extend([Write(root(0), table(last(3))), Dsb]);
    let va = address(1);
    let asid = Some(1);
    let last_only = false;
    gives.push(Tlbi(
        Drop::Page {
            va,
            asid,
            last: last_only,
        },
        true,
    ));
    gives.extend([Dsb, other(last(0), 0, false)]);
    add(
        "a table goes while a vCPU walks",
        tables(false, false),
        vec![(C, gives), (A, [Run(0, 0), Run(0, 1)].repeat(6))],
    );
    add(
        "code that changes while a unit is made of it",
        tables(false, false),
        vec![
            (
                A,
                vec![
                    Code(0, 0, 50),
                    Dsb,
                    ic(0),
                    Dsb,
                    Run(0, 0),
                    Code(0, 1, 51),
                    Dsb,
                    ic(0),
                    Dsb,
                ],
            ),
            (A, [&round[..], &round, &round].concat()),
            (
                A,
                vec![Run(0, 1), Run(0, 0), Run(0, 1), Run(1, 1), Run(0, 1)],
            ),
        ],
    );
    add(
        "a unit goes while another vCPU asks for it",
        tables(false, false),
        vec![
            (A, vec![Run(0, 0), Code(0, 0, 50), Dsb, ic(0), Dsb]),
            (
                A,
                vec![Run(0, 0), Run(1, 0), Run(0, 1), Run(1, 0), Run(0, 0)],
            ),
            (
                A,
                vec![Run(0, 1), Run(1, 1), Run(0, 1), Run(1, 1), Run(0, 1)],
            ),
        ],
    );
    add(
        "a global page and a TLBI for another ASID",
        tables(true, GLOBAL),
        vec![
            (
                B,
                vec![
                    Run(0, 0),
                    other(last(0), 9, GLOBAL),
                    Dsb,
                    at(0, Some(2), true),
                    Dsb,
                    Run(0, 0),
                ],
            ),
            (A, [&round[..], &round, &round].concat()),
        ],
    );
    let loops = [Run(0, 0), Run(0, 1), Run(0, 0), Run(0, 1)];
    for (name, drop) in [
        (
            "a loop in a page and a TLBI of its own",
            at(0, Some(1), false),
        ),
        (
            "a loop in a page and a TLBI of its own for the ASID",
            Tlbi(Drop::Asid(1), false),
        ),
        (
            "a loop in a page and a TLBI of its own for all",
            Tlbi(Drop::All, false),
        ),
    ] {
        add(
            name,
            tables(false, false),
            vec![
                (
                    A,
                    [&loops[..], &change, &[drop, Dsb], &loops, &turns, &loops].concat(),
                ),
                (A, [&loops[..], &loops].concat()),
            ],
        );
    }
    add(
        "a TLBI of its own in another program",
        tables(true, false),
        vec![
            (
                B,
                [
                    &[Run(0, 0), Do::Program(D), Run(0, 0)][..],
                    &change,
                    &[
                        at(0, None, false),
                        Dsb,
                        Run(0, 0),
                        Do::Program(B),
                        Run(0, 0),
                    ],
                ]
                .concat(),
            ),
            (C, vec![Run(0, 0)]),
        ],
    );
    add(
        "a TLBI of its own behind one for all",
        tables(false, false),
        vec![
            (
                A,
                [
                    &[Run(0, 0), Run(0, 1)][..],
                    &change,
                    &[at(0, Some(1), false), Dsb, Run(0, 1), Run(0, 0)],
                ]
                .concat(),
            ),
            (C, vec![at(0, None, true)]),
        ],
    );
    add(
        "a vCPU that sleeps, and goes on where it was",
        tables(false, false),
        vec![
            (C, [&change[..], &there].concat()),
            (
                A,
                [
                    &[Run(0, 0), Run(0, 1), Call(1, 0), Sleep, Ret, Sleep][..],
                    &[Run(0, 0), Run(0, 1), Sleep, Run(0, 0)],
                ]
                .concat(),
            ),
        ],
    );
    add(
        "a page that comes back",
        tables(false, false),
        vec![
            (
                A,
                [
                    &round[..],
                    &change,
                    &there,
                    &round,
                    &[other(last(0), 0, false), Dsb],
                    &there,
                    &round,
                ]
                .concat(),
            ),
            (A, [&round[..], &round, &round, &round].concat()),
        ],
    );
    all
}

/// Those with drops for room, and links that this cuts.
fn with_drops() -> Vec<(&'static str, History)> {
    let mut all = Vec::new();
    let mut add = |name, cpus| {
        let words = tables(false, false);
        all.push((name, alone(words, cpus)));
    };
    let along = [Run(0, 0), Run(1, 0), Run(2, 0), Run(3, 0)];
    let drops = [Room(0), Room(1), Room(2), Room(0), Room(1)];
    add(
        "pages are dropped while others run and link them",
        vec![
            (A, [&along[..], &drops, &along, &drops].concat()),
            (A, [&along[..], &along, &along].concat()),
            (A, [&along[..], &along].concat()),
        ],
    );
    add(
        "a number is given again",
        vec![
            (
                A,
                [&along[..], &drops, &[Run(0, 1), Run(3, 1)], &drops, &along].concat(),
            ),
            (
                B,
                [
                    &along[..],
                    &[Do::Program(A)],
                    &along,
                    &[Do::Program(B)],
                    &along,
                ]
                .concat(),
            ),
            (C, [&along[..], &[Room(3), Room(4)], &along].concat()),
        ],
    );
    add(
        "a drop, and a TLBI for the same page",
        vec![
            (
                C,
                vec![
                    Await(1),
                    other(last(0), 9, false),
                    Dsb,
                    Tell,
                    Await(3),
                    at(0, Some(1), true),
                    Dsb,
                ],
            ),
            (
                A,
                [
                    &[Run(0, 0), Run(0, 1), Tell][..],
                    &[Run(0, 0), Run(0, 1)].repeat(40),
                ]
                .concat(),
            ),
            (B, vec![Await(2), Room(0), Tell]),
        ],
    );
    all
}

/// The second program has the first one's frames in its other table, and the third has them in the other order.
fn elsewhere() -> Vec<(u64, u64)> {
    let mut words = std::vec![(root(1) + 8, table(last(3))), (root(2) + 8, table(last(4)))];
    for (at, to) in [
        (last(3), 0),
        (last(3) + 8, 1),
        (last(4), 1),
        (last(4) + 8, 0),
    ] {
        words.push((at, page(frame(to), false)));
    }
    words
}

/// Programs with the same code at other addresses, one after the other.
fn with_moves() -> Vec<(&'static str, History)> {
    let mut all = Vec::new();
    let mut words = tables(false, false);
    words.extend(elsewhere());
    let mut add = |name, cpus| {
        let words = words.clone();
        all.push((name, alone(words, cpus)));
    };
    let its = [Run(0, 0), Run(1, 0), Run(0, 1), Run(1, 0)];
    let next = [Run(4, 0), Run(5, 0), Run(4, 1), Run(5, 0)];
    let ends = [Write(root(0), 0), Dsb, Tlbi(Drop::Asid(1), true), Dsb];
    let again = [Write(root(0), table(last(0))), Dsb];
    add(
        "the code of a program that ends goes to the next",
        vec![
            (A, [&its[..], &[Do::Program(C)], &ends, &next].concat()),
            (B, [&next[..], &next, &next, &next].concat()),
            (A, [&its[..], &its, &its].concat()),
        ],
    );
    add(
        "a hint, and the memory of its exit given away",
        vec![
            (
                A,
                [
                    &[Run(0, 0), Run(1, 0), Do::Program(B)][..],
                    &ends,
                    // Both pages lose their places, and there are others for a while.
                    &[Run(4, 0), Run(5, 0), Sleep],
                    &again,
                    &[Do::Program(A), Run(0, 0)],
                    &[Code(0, 0, 50), Dsb, ic(0), Dsb, Run(0, 0), Sleep],
                    &[Room(2), Room(3), Sleep, Do::Program(B)],
                    &[Run(4, 0), Run(5, 0), Run(4, 0), Run(5, 0)],
                ]
                .concat(),
            ),
            (C, vec![Run(0, 0)]),
        ],
    );
    add(
        "code that is wanted back",
        vec![
            (
                A,
                [&its[..], &ends, &again, &its, &ends, &again, &its].concat(),
            ),
            (B, [&next[..], &next, &next].concat()),
            (C, [&next[..], &next, &next].concat()),
        ],
    );
    add(
        "code that changes while it moves",
        vec![
            (
                A,
                [
                    &its[..],
                    &ends,
                    &[Code(0, 0, 50), Dsb, ic(0), Dsb],
                    &again,
                    &its,
                ]
                .concat(),
            ),
            (B, [&next[..], &next, &next].concat()),
            (
                C,
                [&next[..], &[Code(1, 0, 51), Dsb, ic(1), Dsb], &next].concat(),
            ),
        ],
    );
    all
}

/// The first of these orders in which it goes wrong.
fn search(
    history: &History,
    mut orders: Range<u64>,
    without: &'static str,
) -> Option<(u64, String)> {
    orders.find_map(|order| Some((order, went(history, order, without).err()?)))
}

fn stands_still(why: &str) -> bool {
    why.ends_with("asks for ever") || why == "everybody waits"
}

fn shrink(mut history: History, mut fault: (u64, String), without: &'static str) -> String {
    let mut again = true;
    let end = Instant::now() + Duration::from_secs(10);
    while core::mem::take(&mut again) {
        for cpu in 0..history.cpus.len() {
            let mut at = 0;
            while at < history.cpus[cpu].1.len() && Instant::now() < end {
                let mut smaller = history.clone();
                smaller.cpus[cpu].1.remove(at);
                let still = search(&smaller, 0..2000, without);
                match still.filter(|still| stands_still(&still.1) == stands_still(&fault.1)) {
                    Some(still) => (history, fault, again) = (smaller, still, true),
                    None => at += 1,
                }
            }
        }
    }
    let (order, why, runs) = (fault.0, fault.1, history.runs);
    std::format!("order {order}, runs: {runs}: {why}\n{:x?}", history.cpus)
}

fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

fn hold(all: Vec<(&'static str, History)>, orders: u64) {
    let orders = number("PAGES_ORDERS").unwrap_or(orders);
    let mut wrong = String::new();
    for (name, history) in all {
        if let Some(fault) = search(&history, 0..orders, "") {
            wrong += &std::format!("{name}: {}\n\n", shrink(history, fault, ""));
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Each step, left out, has some history go wrong: else that step, or the model, is good for nothing.
fn is_needed(all: &[(&'static str, History)], steps: &[&'static str], orders: u64) {
    let orders = number("PAGES_MUTANTS").unwrap_or(orders);
    let mut never = Vec::new();
    let named = |name| std::env::var(name).unwrap_or_default();
    let (only, within) = (named("PAGES_STEP"), named("PAGES_HISTORY"));
    let all: Vec<_> = all.iter().filter(|one| one.0.contains(&within)).collect();
    for &step in steps.iter().filter(|step| step.contains(&only)) {
        let begun = Instant::now();
        // Few orders of all, then more.
        let tries = [0..100, 100..1000, 1000..orders].into_iter();
        let mut tries = tries.flat_map(|orders| all.iter().map(move |one| (one, orders.clone())));
        let found = tries.find_map(|((name, history), orders)| {
            let mut orders = orders;
            // To stand still is another fault.
            while let Some((order, why)) = search(history, orders.clone(), step) {
                if !stands_still(&why) {
                    return Some((name, order, why));
                }
                orders.start = order + 1;
            }
            None
        });
        if let Some((name, order, why)) = found {
            let took = begun.elapsed().as_secs_f32();
            std::println!("without \"{step}\": {took:.1} s, {name}, order {order}: {why}");
        } else {
            std::println!("without \"{step}\": nothing");
            never.push(step);
        }
    }
    assert!(never.is_empty(), "nothing goes wrong without {never:?}");
}

#[test]
fn no_vcpu_runs_what_its_own_walk_did_not_find() {
    hold(named(), 300);
}

#[test]
fn pages_and_numbers_go_and_are_given_again() {
    hold(with_drops(), 300);
}

#[test]
fn pages_move_to_other_addresses() {
    hold(with_moves(), 300);
}

/// Programs that have one page in common and others beside it, all in one run.
fn with_runs() -> Vec<(&'static str, History)> {
    let mut all = Vec::new();
    let mut add = |name, changes: &[(u64, u64)], cpus| {
        let mut words = tables(false, false);
        words.extend(changes.iter().copied());
        all.push((name, alone(words, cpus)));
    };
    let own = |to| page(frame(to), false);
    let along = [Run(0, 0), Run(1, 0), Run(2, 0)];
    let stays = [Run(0, 0), Run(0, 1)].repeat(4);
    add(
        "a set for a program that its vCPU has not been in",
        &[],
        vec![
            (
                A,
                [&along[..], &[Do::Program(B), Do::Program(C)], &along].concat(),
            ),
            (B, vec![Sleep]),
        ],
    );
    add(
        "a page that is not global beside one that is",
        &[(last(0), page(frame(0), GLOBAL))],
        vec![
            (
                A,
                [&[Run(0, 0), Run(1, 0), Tell][..], &stays, &stays].concat(),
            ),
            (
                C,
                vec![
                    Await(1),
                    other(last(0), 9, GLOBAL),
                    Dsb,
                    at(0, Some(2), true),
                    Dsb,
                ],
            ),
        ],
    );
    let change = [other(last(0) + 8, 9, false), Dsb, at(1, Some(1), true), Dsb];
    let common = [(last(1), own(0)), (last(1) + 8, own(1))];
    add(
        "a page is changed before it has come to its run",
        &common,
        vec![
            (A, along[..2].repeat(6)),
            (C, change.to_vec()),
            (B, along[..2].repeat(6)),
        ],
    );
    add(
        "another program's page comes while a vCPU is in the run",
        &[(last(1), own(0))],
        vec![
            (A, [&stays[..], &along].concat()),
            (B, along.repeat(2)),
            (A, [&stays[..2], &along].concat()),
        ],
    );
    // The second page is in common, and then not the third program's.
    add(
        "a page leaves its run, and a vCPU goes on from it",
        &[
            (last(1) + 8, own(1)),
            (last(2) + 8, own(1)),
            (last(2) + 16, own(2)),
        ],
        vec![
            (
                A,
                [&along[1..].repeat(4), &change[..], &along[1..].repeat(2)].concat(),
            ),
            (B, along[1..].repeat(6)),
            (C, along[1..].repeat(6)),
        ],
    );
    // The third program goes on from the page for the first time as that leaves its run. Then the second comes, which has
    // something else behind it.
    let (first, second) = (Run(1, 1), Run(2, 1));
    let begins = [&[Run(2, 0), first, Sleep, Tell, Await(3)][..], &change].concat();
    add(
        "a page leaves its run as a way out of it is linked",
        &[
            (last(1) + 8, own(1)),
            (last(2) + 8, own(1)),
            (last(2) + 16, own(2)),
        ],
        vec![
            (A, [&begins[..], &[Tell, Run(1, 0), Tell]].concat()),
            (B, vec![Await(1), Sleep, Tell, Await(6), first, second]),
            (
                C,
                vec![Await(1), Sleep, Tell, Await(4), first, second, Tell],
            ),
        ],
    );
    all
}

#[test]
fn a_mark_for_a_run_says_that_each_page_was_found() {
    hold(in_runs(with_runs()), 300);
    hold(in_runs(named()), 300);
    hold(in_runs(with_drops()), 300);
    hold(in_runs(with_moves()), 300);
}

#[test]
#[ignore = "takes minutes"]
fn each_step_of_runs_is_needed() {
    let steps = [
        "reads the log",
        "the log again",
        "the log first",
        "an entry's run again",
        "global stays with the run",
        "reads anew without a mark",
        "another space reads anew",
        "others' marks as it comes",
        "who brings it walks again",
        "nobody before who brings it",
        "not straight at first",
        "the number last",
        "says that it leaves",
        "the ways in are cut",
        "the ways out are cut",
        "a moment as it leaves",
        "the source's run behind the claim",
        "the ring is one short",
        "leaves, then goes",
    ];
    let all = with_runs().into_iter().chain(named()).chain(with_drops());
    let all = all.chain(with_moves());
    is_needed(&in_runs(all.collect()), &steps, 20_000);
}

#[test]
#[ignore = "takes minutes"]
fn each_step_of_moves_is_needed() {
    let steps = [
        "a moment behind the cut",
        "a hint's source first",
        "a hint's address",
    ];
    is_needed(&with_moves(), &steps, 20_000);
}

#[test]
#[ignore = "takes minutes"]
fn each_step_of_taking_and_asking_is_needed() {
    let steps = [
        "behind the marks",
        "behind the start of a walk",
        "walks again",
        "waits for walks",
        "changes again",
        "leaving",
        "asks who else has taken",
        "behind doubt",
        "behind in use",
        "doubt goes first",
        "doubt at a switch",
        "global for every ASID",
        "by address first",
        "a unit's changes again",
        "good for comes last",
        "straight links are cut",
        "was quiet since",
        "its own TLBI lets go",
        "who wakes has let go",
        "behind starts",
    ];
    let all: Vec<_> = named().into_iter().chain(with_drops()).collect();
    is_needed(&all, &steps, 20_000);
}

#[test]
#[ignore = "takes minutes"]
fn each_step_of_drops_and_links_is_needed() {
    let steps = [
        "life again",
        "starts again",
        "behind an entry",
        "the place it wants",
        "the source again",
        "odd first",
        "out of the indexes last",
        "a moment before the memory",
        "a moment before the number",
    ];
    is_needed(&with_drops(), &steps, 20_000);
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) % n
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Marks,
    Drops,
    Moves,
}

fn random(seed: u64, kind: Kind) -> History {
    let random = &mut Random((seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
    random.below(1);
    let global = random.below(3) == 0;
    let shares = random.below(2) == 0;
    let mut words = tables(shares, global);
    if kind == Kind::Moves {
        words.extend(elsewhere());
    }
    let programs = [A, B, C, D];
    let list = |random: &mut Random| {
        let mut list = Vec::new();
        for _ in 0..4 + random.below(10) {
            let mut place = random.below(3) as usize;
            if kind == Kind::Moves && random.below(2) == 0 {
                place = 4 + place % 2;
            }
            let word = random.below(2) as usize;
            let next = match random.below(if kind == Kind::Marks { 13 } else { 14 }) {
                0..5 => Run(place, word),
                5 => Call(place, word),
                6 => Ret,
                7 | 8 => Do::Program(programs[random.below(4) as usize]),
                9 | 10 => {
                    let tables = if kind == Kind::Moves { 5 } else { 3 };
                    let entry = last(random.below(tables)) + random.below(3) * 8;
                    let frames = if kind == Kind::Moves { 3 } else { 12 };
                    let to = page(frame(random.below(frames)), global);
                    list.push(if random.below(5) == 0 {
                        Write(root(random.below(3)), table(last(random.below(3))))
                    } else {
                        Write(entry, if random.below(6) == 0 { 0 } else { to })
                    });
                    list.push(Dsb);
                    let asid = 1 + random.below(4) as u16;
                    let drop = match random.below(6) {
                        0 => Drop::All,
                        1 => Drop::Asid(asid),
                        n => Drop::Page {
                            va: address(place),
                            asid: (n < 4).then_some(asid),
                            last: false,
                        },
                    };
                    list.push(Tlbi(drop, random.below(3) != 0));
                    Dsb
                }
                11 => {
                    let of = random.below(if kind == Kind::Moves { 3 } else { 12 });
                    let says = 40 + random.below(4) as u8;
                    list.extend([Code(of as usize, word, says), Dsb, ic(of)]);
                    Dsb
                }
                12 if random.below(2) == 0 => Sleep,
                12 => Run(place, word),
                _ => Room(random.below(NUMBERS as u64) as usize),
            };
            list.push(next);
        }
        list
    };
    let count = 2 + random.below(2);
    let cpus = (0..count)
        .map(|_| (programs[random.below(4) as usize], list(random)))
        .collect();
    History {
        words,
        cpus,
        runs: random.below(3) != 0,
    }
}

fn random_ones(kind: Kind) {
    let end = Instant::now() + Duration::from_secs(number("ORDERS_SECONDS").unwrap_or(1));
    let first = number("ORDERS_FIRST").unwrap_or(0) << 32;
    let mut at = number("ORDERS_AT").unwrap_or(first);
    let first = at;
    while Instant::now() < end {
        let history = random(at, kind);
        if let Some(fault) = search(&history, 0..40, "") {
            panic!("history {at}, {}", shrink(history, fault, ""));
        }
        at += 1;
    }
    std::println!("{} histories", at - first);
}

#[test]
fn random_histories_of_pages() {
    random_ones(Kind::Marks);
}

#[test]
fn random_histories_of_pages_with_drops() {
    random_ones(Kind::Drops);
}

#[test]
fn random_histories_of_pages_that_move() {
    random_ones(Kind::Moves);
}
