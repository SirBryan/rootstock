//! What the vCPUs do: histories that were wrong once, or would be if one step of the code were left out, and random
//! ones. [`orders`](super) says how to run them for longer.
use core::ops::Range;
use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::string::String;
use std::time::{Duration, Instant};
use std::vec::Vec;

use super::guest::{All, Do, History, KERNEL_FRAME, run};
use super::tlb::{Drop, PAGE, PAGES, PART, PARTS, Program, page, table};
use super::turns::{Choice, Ran, every};
use Do::{Await, Bl, Call, Code, Dsb, Loop, Ret, Run, Start, Tell, Tlbi, Write};

const GLOBAL: bool = true;

/// First tables of programs, tables of the last level, and frames of code.
const fn root(n: u64) -> u64 {
    0x100_0000 + n * PAGE
}
const fn last(n: u64) -> u64 {
    0x200_0000 + n * PAGE
}
const fn frame(n: u64) -> u64 {
    0x300_0000 + n * PAGE
}

/// The entry that leads to a table of the last level, or none.
const fn to(part: Option<u64>) -> u64 {
    match part {
        Some(n) => table(last(n)),
        None => 0,
    }
}

/// Programs, each with the numbers of its tables of the last level. Those have pages from a frame of their own on.
fn tables(programs: &[&[Option<u64>]], global: bool) -> BTreeMap<u64, u64> {
    let mut words = BTreeMap::new();
    for (program, parts) in (0..).zip(programs) {
        for (at, &part) in (0..).zip(*parts) {
            words.insert(root(program) + at * 8, to(part));
            for (part, n) in part
                .into_iter()
                .flat_map(|part| (0..PAGES).map(move |n| (part, n)))
            {
                words.insert(last(part) + n * 8, page(frame(part * PAGES + n), global));
            }
        }
    }
    words
}

/// Runs a history in this order, or says what is wrong.
fn went(history: &History, choice: Choice) -> Result<Ran, String> {
    catch_unwind(AssertUnwindSafe(|| run(history, choice))).map_err(|panic| {
        let text = panic.downcast::<String>().map(|text| *text);
        text.unwrap_or_else(|panic| panic.downcast_ref::<&str>().map_or("?", |text| text).into())
    })
}

fn seed(number: u64) -> Choice {
    Choice::Seed {
        state: (number + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15),
        one_in: [2, 5, 20, 60, 20, 60, 200, 200][number as usize % 8],
        naps: [0, 0, 0, 0, 50, 20, 10, 40][number as usize % 8],
    }
}

/// Some order in which it goes wrong, by a number of [`seed`].
fn search(history: &History, mut orders: Range<u64>) -> Option<(u64, String)> {
    orders.find_map(|number| Some((number, went(history, seed(number)).err()?)))
}

/// The history without the steps that the fault does not need, as far as that is found in some seconds.
fn shrink(mut history: History, mut fault: (u64, String)) -> String {
    let end = Instant::now() + Duration::from_secs(5);
    let mut again = true;
    while core::mem::take(&mut again) {
        for cpu in 0..history.cpus.len() {
            let mut at = 0;
            while at < history.cpus[cpu].1.len() && Instant::now() < end {
                let mut smaller = history.clone();
                smaller.cpus[cpu].1.remove(at);
                if let Some(still) = search(&smaller, 0..100) {
                    (history, fault, again) = (smaller, still, true);
                } else {
                    at += 1;
                }
            }
        }
    }
    std::format!("order {}: {}\n{history:#x?}", fault.0, fault.1)
}

/// What the environment has for a name.
fn number(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.parse().ok()
}

/// All orders with one switch or none, and random ones: some thousands, or for as many seconds as the environment says.
fn hold(history: &History) {
    let orders = every(1, |picks| {
        let choice = Choice::Given(picks.clone());
        went(history, choice).unwrap_or_else(|why| panic!("{why}\n{picks:?} of {history:#x?}"))
    });
    assert!(orders > 10, "{orders} orders");
    let end = Instant::now() + Duration::from_secs(number("ORDERS_SECONDS").unwrap_or(0));
    let mut orders = (0..)
        .step_by(100)
        .take_while(|&first| first < 3000 || Instant::now() < end);
    if let Some(fault) = orders.find_map(|first| search(history, first..first + 100)) {
        panic!("{}", shrink(history.clone(), fault));
    }
}

/// Every order in which the vCPUs take turns as `order` says: one after the other for so many steps, of `(each, most)`
/// every `each` up to `most`, and the last ones as far as they get. For what takes several stops at the right places.
fn hold_stops(history: &History, order: &[(usize, usize, usize)], last: &[usize]) {
    let mut lengths = vec![1; order.len()];
    loop {
        let stops = order.iter().zip(&lengths).map(|(of, &steps)| (of.0, steps));
        let last = last.iter().map(|&cpu| (cpu, usize::MAX));
        let plan: VecDeque<_> = stops.chain(last).collect();
        if let Err(why) = went(history, Choice::Plan(plan.clone())) {
            panic!("{why}\n{plan:?} of {history:#x?}");
        }
        let more = lengths
            .iter_mut()
            .zip(order)
            .find_map(|(steps, &(_, each, most))| {
                if *steps + each <= most {
                    *steps += each;
                    return Some(());
                }
                *steps = 1;
                None
            });
        if more.is_none() {
            return;
        }
    }
}

const A: Program = (1, root(0));
const B: Program = (2, root(1));
const C: Program = (3, root(2));

const EVERYWHERE: All = All::Cpus;
/// `TLBI VAAE1IS` and its kin.
fn all_at(va: u64, all: All) -> Do {
    let drop = Drop::Page {
        va,
        asid: None,
        last: false,
    };
    Tlbi(drop, all)
}

#[test]
fn a_page_that_is_taken_away_is_left() {
    for (global, all) in [
        (false, EVERYWHERE),
        (GLOBAL, EVERYWHERE),
        (GLOBAL, All::Here),
    ] {
        hold(&History {
            words: tables(&[&[Some(0)]], global),
            cpus: vec![
                (A, vec![Run(0), Run(PAGE), Loop(PAGE)]),
                (
                    A,
                    vec![
                        Run(PAGE),
                        Write(last(0) + 8, page(frame(9), global)),
                        Dsb,
                        all_at(PAGE, all),
                        Dsb,
                        Run(PAGE),
                    ],
                ),
            ],
            room: (32, 4),
        });
    }
}

/// Nobody else has had the program, so a `TLBI` for one vCPU will do.
#[test]
fn a_page_that_was_another_before_a_vcpu_first_came_is_looked_at() {
    hold(&History {
        words: tables(&[&[Some(0)], &[Some(0)], &[None]], GLOBAL),
        cpus: vec![
            (C, vec![Await(1), Do::Program(A), Run(0)]),
            (
                A,
                vec![
                    Run(0),
                    Write(last(0), page(frame(9), GLOBAL)),
                    Dsb,
                    all_at(0, All::Here),
                    Dsb,
                    Tell,
                ],
            ),
        ],
        room: (32, 4),
    });
}

/// A `TLBI` for an address drops what is global there for every ASID, also if it names another one. So do those for the
/// last level alone. The other program has a page of its own there, and neither shares any.
#[test]
fn a_global_page_goes_with_a_tlbi_that_names_another_asid() {
    for (asid, last_level) in [(2, false), (3, true)] {
        for all in [EVERYWHERE, All::Here] {
            let drop = Drop::Page {
                va: 0,
                asid: Some(asid),
                last: last_level,
            };
            let change = [
                Write(last(0), page(frame(9), GLOBAL)),
                Dsb,
                Tlbi(drop, all),
                Dsb,
            ];
            let other = if all == EVERYWHERE {
                vec![Run(0), Loop(0)]
            } else {
                vec![Run(0), Run(PAGE)]
            };
            hold(&History {
                words: tables(&[&[Some(0)], &[Some(1)], &[None]], GLOBAL),
                cpus: vec![
                    (A, [&[Run(0)][..], &change, &[Run(0)]].concat()),
                    (B, vec![Run(0), Run(PAGE)]),
                    (A, other),
                ],
                room: (32, 4),
            });
        }
    }
}

#[test]
fn a_table_that_is_used_again_while_no_vcpu_has_it_is_looked_at() {
    // No program that leads to the table is on a vCPU at the TLBI. Then its memory is another table, and it is back, in
    // a program that the vCPU knows.
    hold(&History {
        words: tables(&[&[Some(0)], &[Some(0)], &[None]], GLOBAL),
        cpus: vec![
            (
                A,
                vec![
                    Run(0),
                    Do::Program(C),
                    Write(root(0), 0),
                    Write(root(1), 0),
                    Dsb,
                    all_at(0, EVERYWHERE),
                    Dsb,
                    Write(last(0), page(frame(9), GLOBAL)),
                    Write(root(0), to(Some(0))),
                    Dsb,
                    Do::Program(A),
                    Run(0),
                ],
            ),
            (C, vec![]),
        ],
        room: (32, 4),
    });
}

#[test]
fn a_tlbi_for_all_waits_for_code_that_another_vcpus_own_tlbi_dropped() {
    hold(&History {
        words: tables(&[&[Some(0)]], GLOBAL),
        cpus: vec![
            (A, vec![Run(0), Loop(0)]),
            (
                A,
                vec![
                    Run(0),
                    Write(last(0), page(frame(9), GLOBAL)),
                    Dsb,
                    all_at(0, All::Here),
                    Dsb,
                    Run(PAGE),
                    all_at(0, EVERYWHERE),
                    Dsb,
                ],
            ),
        ],
        room: (32, 4),
    });
}

#[test]
fn a_program_that_ends_leaves_its_tables_to_the_others_and_they_still_hear_of_a_change() {
    hold(&History {
        words: tables(&[&[Some(0)], &[Some(0)], &[None]], GLOBAL),
        cpus: vec![
            (A, vec![Run(0), Run(PAGE), Loop(0)]),
            (
                B,
                vec![
                    Run(0),
                    Write(root(1), 0),
                    Dsb,
                    all_at(0, EVERYWHERE),
                    Dsb,
                    Do::Program(A),
                    Run(PAGE),
                    Write(last(0), page(frame(9), GLOBAL)),
                    Dsb,
                    all_at(0, EVERYWHERE),
                    Dsb,
                    Run(0),
                ],
            ),
        ],
        room: (32, 4),
    });
}

/// The code of the table that the program had stays, for the other vCPU.
#[test]
fn who_gives_its_program_another_table_runs_no_more_of_the_last_one() {
    for all in [All::Here, EVERYWHERE] {
        let other = [Write(root(0) + 8, to(Some(2))), Dsb, all_at(PART, all), Dsb];
        let then = [Run(PART), Run(0), Run(PART)];
        hold(&History {
            words: tables(&[&[Some(0), Some(1)], &[Some(0), Some(1)]], GLOBAL)
                .into_iter()
                .chain([(last(2), page(frame(9), GLOBAL))])
                .collect(),
            cpus: vec![
                (A, [&[Run(0), Run(PART)], &other[..], &then].concat()),
                (B, vec![Run(PART), Loop(PART)]),
            ],
            room: (32, 4),
        });
    }
}

/// Two programs share both tables, and the first vCPU to come has its own as they were.
#[test]
fn who_is_given_another_table_by_another_vcpu_runs_no_more_of_the_last_one() {
    for drop in [all_at(PART, EVERYWHERE), Tlbi(Drop::All, EVERYWHERE)] {
        let other = [Write(root(0) + 8, to(Some(2))), Dsb, drop, Dsb];
        hold(&History {
            words: tables(&[&[Some(0), Some(1)], &[Some(0), Some(1)]], GLOBAL)
                .into_iter()
                .chain([(last(2), page(frame(9), GLOBAL))])
                .collect(),
            cpus: vec![
                (
                    B,
                    [&[Run(PART), Await(1)][..], &other, &[Run(PART), Run(0)]].concat(),
                ),
                (A, vec![Run(0), Run(PART), Tell, Run(PART), Loop(PART)]),
            ],
            room: (32, 4),
        });
    }
}

/// A vCPU does a `TLBI` for itself alone, of an ASID or of all, behind a change of another one's that nobody else is
/// told of. It sees the change from then on, also in a program that it does not run just then. The others may go on with
/// what they have, or be about to find it, by a walk from before the change.
#[test]
fn who_drops_all_of_its_own_sees_every_change_from_before() {
    let change = Write(last(0) + 8, page(frame(9), false));
    for drop in [Drop::Asid(1), Drop::All] {
        for run in [Run, Call] {
            for there in [A, C] {
                let sees = [run(0), run(PAGE), run(0)];
                let own = [
                    Do::Program(there),
                    Await(1),
                    Tlbi(drop, All::Here),
                    Dsb,
                    Do::Program(A),
                ];
                hold(&History {
                    words: tables(&[&[Some(0)], &[Some(1)], &[Some(2)]], false),
                    cpus: vec![
                        (A, [&sees[..], &own, &sees].concat()),
                        (C, vec![change, Dsb, Tell]),
                        (A, vec![Run(PAGE), Run(0), Run(PAGE)]),
                    ],
                    room: (32, 6),
                });
            }
        }
    }
}

/// Another vCPU has walked before the change, and makes the unit and a link to it once this one has looked.
#[test]
fn what_is_found_by_an_old_walk_comes_too_late_for_who_has_looked() {
    let own = [Write(last(0) + 8, page(frame(9), false)), Dsb];
    let runs = [Run(0), Run(PAGE), Run(0)];
    for drop in [Drop::Asid(1), Drop::All] {
        let drops = [Tlbi(drop, All::Here), Dsb, Run(0), Tell, Await(4)];
        let history = History {
            words: tables(&[&[Some(0)]], false),
            cpus: vec![
                (
                    A,
                    [&[Run(0), Tell, Await(2)], &own[..], &drops, &runs].concat(),
                ),
                (
                    A,
                    [&[Run(0), Await(1), Start], &runs[1..], &runs, &[Tell]].concat(),
                ),
            ],
            room: (32, 4),
        };
        hold(&history);
        hold_stops(&history, &[(1, 1, 120)], &[0, 1, 0]);
    }
}

/// The same of a page that programs have in common, by an entry of its table and by another table.
#[test]
fn who_drops_all_of_its_own_sees_every_change_of_what_programs_share() {
    let page = Write(last(1), page(frame(9), GLOBAL));
    let table = Write(root(0) + 8, to(Some(2)));
    for (change, there) in [(page, A), (page, B), (table, A), (table, B)] {
        let sees = [Run(0), Run(PART), Run(0)];
        let own = [
            Do::Program(there),
            Await(1),
            Tlbi(Drop::All, All::Here),
            Dsb,
            Do::Program(A),
        ];
        hold(&History {
            words: tables(&[&[Some(0), Some(1)], &[Some(0), Some(1)], &[None]], GLOBAL)
                .into_iter()
                .chain([(last(2), self::page(frame(8), GLOBAL))])
                .collect(),
            cpus: vec![
                (A, [&sees[..], &own, &sees].concat()),
                (C, vec![change, Dsb, Tell]),
                (B, vec![Run(PART), Run(0), Run(PART)]),
            ],
            room: (32, 6),
        });
    }
}

#[test]
fn another_table_is_seen_by_who_runs_the_program_and_by_who_comes_back_to_it() {
    let other = Write(root(0) + 8, to(Some(2)));
    let words = tables(&[&[Some(0), Some(1)], &[Some(0), Some(2)], &[None]], GLOBAL);
    let comes_back = [Do::Program(C), Do::Program(A)];
    for drop in [Drop::Asid(1), Drop::All] {
        for between in [&[][..], &comes_back] {
            let runs = [Run(0), Run(PART), Run(0), Run(PART)];
            hold(&History {
                words: words.clone(),
                cpus: vec![
                    (A, [&runs[..2], between, &runs, between, &runs].concat()),
                    (B, vec![Run(PART), other, Dsb, Tlbi(drop, EVERYWHERE), Dsb]),
                ],
                room: (32, 4),
            });
        }
    }
}

/// One drop begins, the program goes on with its table, the other drop begins, the first ends, and another program asks
/// for a table.
#[test]
fn two_drops_of_one_asid_give_no_table_away_that_is_in_use() {
    let drop = Tlbi(Drop::Asid(1), EVERYWHERE);
    let runs = [Run(0), Run(PAGE)];
    let history = History {
        words: tables(&[&[Some(0)], &[Some(1)], &[Some(2)]], false),
        cpus: vec![
            (
                C,
                [&[Run(0), Await(2), Start, drop, Do::Program(B)], &runs[..]].concat(),
            ),
            (C, vec![Run(0), Tell, Await(3), Run(0), drop, Run(0)]),
            (
                A,
                [&runs[..], &[Tell, Await(3)], &runs, &runs, &runs].concat(),
            ),
        ],
        // One is for what all programs share.
        room: (32, 3),
    };
    hold(&history);
    hold_stops(&history, &[(0, 1, 40), (2, 3, 60), (1, 3, 40)], &[0, 2, 1]);
}

/// The jump reads the flag, then the table's entry, and then it is there: whoever takes the flag back between any two of
/// these waits for it.
#[test]
fn a_jump_past_the_flag_of_a_part_that_goes_is_waited_for() {
    for drop in [Drop::Asid(1), Drop::All] {
        let history = History {
            words: tables(&[&[Some(0), Some(1)], &[Some(0), Some(1)]], GLOBAL)
                .into_iter()
                .chain([(last(2), page(frame(8), GLOBAL))])
                .collect(),
            cpus: vec![
                (
                    A,
                    vec![
                        Run(0),
                        Run(PART),
                        Tell,
                        Await(2),
                        Start,
                        Run(0),
                        Run(PART),
                        Run(0),
                    ],
                ),
                (
                    B,
                    vec![
                        Await(1),
                        Tell,
                        Await(3),
                        Write(root(0) + 8, to(Some(2))),
                        Dsb,
                        Tlbi(drop, EVERYWHERE),
                        Dsb,
                        Write(last(1), page(frame(9), GLOBAL)),
                        Dsb,
                        all_at(PART, EVERYWHERE),
                        Dsb,
                    ],
                ),
            ],
            room: (32, 4),
        };
        hold(&history);
        hold_stops(&history, &[(0, 1, 120)], &[1, 0]);
    }
}

/// The program's own code jumps to the region's by a register, so the program's table has that as well. It goes from
/// there with the unit, though the part stays the region's and its gate would let everybody in.
#[test]
fn a_regions_unit_that_goes_leaves_the_tables_of_the_programs() {
    const OWN: u64 = 3 * PAGE;
    let back_and_forth = [Run(OWN), Run(PART), Run(OWN), Run(PART)];
    let history = History {
        words: tables(&[&[Some(0), Some(1)], &[Some(2), Some(1)]], GLOBAL)
            .into_iter()
            .chain([0, 2].map(|part| (last(part) + 3 * 8, page(frame(16 + part), !GLOBAL))))
            .collect(),
        cpus: vec![
            (
                A,
                [
                    &back_and_forth[..],
                    &[Tell, Await(2), Start],
                    &back_and_forth,
                    &back_and_forth,
                ]
                .concat(),
            ),
            (
                B,
                [
                    &back_and_forth[..],
                    &[
                        Tell,
                        Await(3),
                        Write(last(1), page(frame(9), GLOBAL)),
                        Dsb,
                        all_at(PART, EVERYWHERE),
                        Dsb,
                    ],
                    &back_and_forth,
                ]
                .concat(),
            ),
        ],
        room: (32, 4),
    };
    hold(&history);
    hold_stops(&history, &[(0, 1, 120)], &[1, 0]);
}

#[test]
fn code_that_is_written_twice_is_dropped_twice() {
    let ic = Tlbi(Drop::Code(frame(0)), EVERYWHERE);
    hold(&History {
        words: tables(&[&[Some(0)], &[Some(0)]], false),
        cpus: vec![
            (A, vec![Run(0), Code(frame(0)), Dsb, ic, Dsb]),
            (
                B,
                vec![Run(0), ic, Dsb, Code(frame(0)), Dsb, ic, Dsb, Run(0)],
            ),
            (A, vec![Run(0), Run(0), Run(0)]),
        ],
        room: (32, 4),
    });
}

/// A drop leaves the lookup tables that no vCPU uses as they are, and who comes back to one is not to find there what
/// went meanwhile: a page that programs share, in both levels.
#[test]
fn a_program_that_comes_back_finds_nothing_that_went_meanwhile() {
    let ic = Tlbi(Drop::Code(frame(0)), EVERYWHERE);
    let changes = [
        [
            Write(last(0), page(frame(9), GLOBAL)),
            Dsb,
            all_at(0, EVERYWHERE),
            Dsb,
        ],
        [Code(frame(0)), Dsb, ic, Dsb],
    ];
    for (at, change) in [(Run as fn(u64) -> Do, changes[0]), (Call, changes[1])]
        .into_iter()
        .chain([(Run as fn(u64) -> Do, changes[1]), (Call, changes[0])])
    {
        let runs = [at(0), at(PAGE)];
        let goes = [Do::Program(B), at(PART), at(0), Tell, Await(2)];
        let comes = [Do::Program(A), at(0), at(PAGE)];
        hold(&History {
            words: tables(&[&[Some(0)], &[Some(0), Some(1)], &[None]], GLOBAL),
            cpus: vec![
                (A, [&runs[..], &goes, &comes, &goes[..2], &comes].concat()),
                (C, [&[Await(1)][..], &change, &[Tell]].concat()),
                (B, vec![Run(PART), Run(0), Run(PART), Run(0)]),
            ],
            room: (32, 6),
        });
    }
}

/// Two drops of a frame at once, and a vCPU that has read its old code between the writes.
#[test]
fn a_drop_that_ends_late_takes_back_nothing_that_a_later_one_said() {
    let ic = Tlbi(Drop::Code(frame(0)), EVERYWHERE);
    let history = History {
        words: tables(&[&[Some(0)], &[Some(0)]], false),
        cpus: vec![
            (A, vec![Await(2), Start, ic, Dsb]),
            (
                A,
                vec![Run(0), Tell, Await(3), Run(0), Run(0), Await(4), Run(0)],
            ),
            (
                B,
                vec![Run(0), Tell, Await(3), Code(frame(0)), Dsb, ic, Dsb, Tell],
            ),
        ],
        room: (32, 4),
    };
    hold(&history);
    hold_stops(&history, &[(0, 1, 40), (1, 1, 80)], &[2, 0, 1]);
}

/// Two drops of a frame at once, and a vCPU that has a page of it woken when both are past that page. The next drop is
/// not to take it for asleep.
#[test]
fn a_drop_says_nothing_of_a_page_that_was_woken_behind_it() {
    let ic = Tlbi(Drop::Code(frame(0)), EVERYWHERE);
    let change = [Code(frame(0)), Dsb, ic, Dsb, Run(0)];
    let history = History {
        words: tables(&[&[Some(0)], &[Some(0)], &[None]], false),
        cpus: vec![
            (C, vec![Await(2), Start, ic, Tell, Dsb]),
            (
                A,
                [&[Run(0), Tell, Await(3), Run(0), Await(5)], &change[..]].concat(),
            ),
            (B, vec![Run(0), Tell, Await(3), ic, Tell, Dsb]),
        ],
        room: (32, 4),
    };
    hold(&history);
    let order = [(0, 1, 40), (2, 1, 40)];
    hold_stops(&history, &order, &[1, 2, 0, 1]);
}

/// Three programs with the same two frames of code, each at addresses of its own.
fn frames_in_common() -> BTreeMap<u64, u64> {
    let mut words = tables(&[&[Some(0)], &[None, Some(1)], &[None, Some(2)]], false);
    words.extend([
        (last(1), page(frame(0), false)),
        (last(1) + 8, page(frame(1), false)),
        (last(2), page(frame(1), false)),
        (last(2) + 8, page(frame(0), false)),
    ]);
    words
}

/// Two programs want the code of one that ends, at the same moment. One gets each page.
#[test]
fn the_code_of_a_program_that_ends_goes_to_one_of_the_next() {
    let its = [Run(0), Run(PAGE), Run(0)];
    let runs = [Run(PART), Run(PART + PAGE), Run(PART), Run(PART + PAGE)];
    let ends = [Write(root(0), 0), Dsb, Tlbi(Drop::Asid(1), EVERYWHERE), Dsb];
    // They begin when it has ended, or run beside it.
    for (told, last) in [(1, Tell), (0, Run(0))] {
        let waits = [Await(told)];
        hold(&History {
            words: frames_in_common(),
            cpus: vec![
                (A, [&its[..], &ends, &[last]].concat()),
                (B, [&waits, &runs[..]].concat()),
                (C, [&waits, &runs[..]].concat()),
            ],
            room: (32, 6),
        });
    }
}

/// The `TLBI` changes nothing, so the program wants its code back that another may have by now.
#[test]
fn who_comes_back_for_code_finds_all_of_it_or_none() {
    let again = |va: u64, asid| {
        let drop = Tlbi(Drop::Asid(asid), EVERYWHERE);
        [Run(va), Run(va + PAGE), Run(va), drop, Dsb]
    };
    hold(&History {
        words: frames_in_common(),
        cpus: vec![
            (A, [again(0, 1), again(0, 1), again(0, 1)].concat()),
            (B, [again(PART, 2), again(PART, 2), again(PART, 2)].concat()),
        ],
        room: (32, 4),
    });
}

/// It has another address then, and other neighbours.
#[test]
fn code_goes_to_no_other_program_before_the_last_vcpu_has_left_it() {
    let runs = [Run(PART), Run(PART + PAGE), Run(PART), Run(PART + PAGE)];
    for drop in [Drop::Asid(1), Drop::All] {
        hold(&History {
            words: frames_in_common(),
            cpus: vec![
                (A, vec![Run(0), Run(PAGE), Run(0), Loop(0)]),
                (C, [&[Tlbi(drop, EVERYWHERE)], &runs[..], &[Dsb]].concat()),
                (B, runs.to_vec()),
            ],
            room: (32, 6),
        });
    }
}

#[test]
fn code_that_changed_while_it_was_asleep_is_not_run_by_the_next_program() {
    let ic = Tlbi(Drop::Code(frame(0)), EVERYWHERE);
    let drop = Tlbi(Drop::Asid(1), EVERYWHERE);
    let runs = [Run(PART), Run(PART + PAGE), Run(PART), Run(PART + PAGE)];
    hold(&History {
        words: frames_in_common(),
        cpus: vec![
            (
                A,
                vec![
                    Run(0),
                    Run(PAGE),
                    drop,
                    Dsb,
                    Tell,
                    Code(frame(0)),
                    Dsb,
                    ic,
                    Dsb,
                ],
            ),
            (B, [&[Await(1)], &runs[..], &runs].concat()),
        ],
        room: (32, 4),
    });
}

/// The caller's code is another when the function returns, or its page is, or its program ended: by another vCPU, or by
/// its own system call.
#[test]
fn a_return_goes_to_no_code_that_was_dropped_since_the_call() {
    let changes = [
        [
            Code(frame(0)),
            Dsb,
            Tlbi(Drop::Code(frame(0)), EVERYWHERE),
            Dsb,
        ],
        [
            Write(last(0), page(frame(9), GLOBAL)),
            Dsb,
            all_at(0, EVERYWHERE),
            Dsb,
        ],
    ];
    // Others then get the memory of what was dropped.
    let others = [Run(PART), Run(PART + PAGE), Run(2 * PAGE), Run(3 * PAGE)];
    for change in changes {
        let own = [&[Run(0), Bl(PAGE)], &change[..], &others, &[Ret(0)]].concat();
        let its = [&[Await(1)], &change[..], &others].concat();
        let waits = vec![Run(0), Bl(PAGE), Tell, Run(PAGE), Loop(PAGE), Ret(0)];
        for (first, second) in [(waits, its), (own, vec![Run(0), Run(PAGE)])] {
            for units in [4, 32] {
                hold(&History {
                    words: tables(&[&[Some(0), Some(1)]], GLOBAL),
                    cpus: vec![(A, first.clone()), (A, second.clone())],
                    room: (units, 4),
                });
            }
        }
    }
}

/// The caller's program changes its address space, and another one takes over its units, at another address.
#[test]
fn a_return_goes_to_no_code_that_another_program_took_over() {
    let drop = [Tlbi(Drop::Asid(1), EVERYWHERE), Dsb];
    let runs = [Run(PART), Run(PART + PAGE), Run(PART), Run(PART + PAGE)];
    hold(&History {
        words: frames_in_common(),
        cpus: vec![
            (
                A,
                vec![Run(0), Bl(PAGE), Tell, Run(PAGE), Loop(PAGE), Ret(0)],
            ),
            (B, [&[Await(1)], &drop[..], &runs, &runs].concat()),
        ],
        room: (32, 4),
    });
}

#[test]
fn el1_goes_on_with_its_own_programs_code() {
    hold(&History {
        words: tables(&[&[Some(0)], &[Some(1)], &[None]], false),
        cpus: vec![
            (
                A,
                vec![Call(0), Do::Program(B), Call(0), Do::Program(A), Call(0)],
            ),
            (C, vec![Tlbi(Drop::All, EVERYWHERE), Dsb]),
        ],
        room: (32, 4),
    });
}

/// The kernel's page is dropped, and once more while EL1 finds code in it for the first drop. The lookup table that EL1
/// shares with everybody refuses that code, but EL1 is not to go on with the table of one program for it: that is of
/// the program that EL0 ran last, and stays when EL1 goes to another one.
#[test]
fn el1_finds_its_own_programs_code_though_the_kernels_was_dropped() {
    let ic = Tlbi(Drop::Code(KERNEL_FRAME), EVERYWHERE);
    let history = History {
        words: tables(&[&[Some(0)], &[Some(1)], &[Some(2)]], false),
        cpus: vec![
            (C, vec![Run(0), Tell, Await(2), Do::Program(B), Call(0)]),
            // EL1 has code of the last program in its table then, and this vCPU needs none of the kernel's page.
            (C, vec![Run(0), Call(0), Await(1), Start, ic, Dsb, ic, Dsb]),
        ],
        room: (32, 6),
    };
    hold(&history);
    hold_stops(&history, &[(1, 40, 121), (0, 1, 150)], &[1, 0]);
}

/// xorshift64.
struct Random(u64);

impl Random {
    fn new(number: u64) -> Random {
        let mut random = Random((number + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        random.below(1);
        random
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

/// Of so many tables of the last level the first are for pages that are global.
const TABLES: u64 = 3;
const PROGRAMS: [Program; 4] = [(1, root(0)), (2, root(1)), (1, root(2)), (3, root(1))];

/// A change of a table or of code, or a `TLBI`, on a vCPU with this program. `global`: the first tables' pages are.
fn kernel_step(random: &mut Random, global: bool, list: &mut Vec<Do>) {
    let all = if random.one_in(3) {
        All::Here
    } else {
        All::Cpus
    };
    let va = random.below(PARTS) * PART + random.below(PAGES) * PAGE;
    let asid = 1 + random.below(3) as u16;
    match random.below(10) {
        0..4 => {
            let n = random.below(TABLES);
            let its = page(frame(random.below(6)), global && n < 2);
            let entry = if random.one_in(5) { 0 } else { its };
            list.push(Write(last(n) + random.below(PAGES) * 8, entry));
        }
        4..7 => {
            let part = (!random.one_in(4)).then(|| random.below(TABLES));
            list.push(Write(
                root(random.below(3)) + random.below(PARTS) * 8,
                to(part),
            ));
        }
        7 => {
            let frame = frame(random.below(6));
            list.extend([Code(frame), Dsb, Tlbi(Drop::Code(frame), All::Cpus)]);
        }
        _ => {}
    }
    let drop = match random.below(6) {
        0 => Drop::All,
        1 | 2 => Drop::Asid(asid),
        n => Drop::Page {
            va,
            asid: (n == 3).then_some(asid),
            last: random.one_in(3),
        },
    };
    if !random.one_in(6) {
        list.push(Dsb);
    }
    if !random.one_in(6) {
        list.push(Tlbi(drop, all));
    }
    if !random.one_in(6) {
        list.push(Dsb);
    }
}

fn random(number: u64) -> History {
    let random = &mut Random::new(number);
    let mut words = tables(
        &[&[Some(0), Some(1)], &[Some(0), Some(2)], &[Some(1), None]],
        true,
    );
    for n in 0..PAGES {
        words.insert(last(2) + n * 8, page(frame(2 * PAGES + n), false));
    }
    // Or no program shares code with another, and they have the same frames in other places.
    let global = random.one_in(2);
    if !global {
        for n in 0..TABLES * PAGES {
            let its = page(frame(random.below(6)), false);
            words.insert(last(n / PAGES) + n % PAGES * 8, its);
        }
    }
    let cpus = 2 + random.below(2);
    let list = |random: &mut Random| {
        let mut list = Vec::new();
        for _ in 0..3 + random.below(6) {
            let va = random.below(PARTS) * PART + random.below(2) * PAGE;
            match random.below(14) {
                0..5 => list.push(Run(va)),
                5 => {
                    let by = [PAGE, PART][random.below(2) as usize];
                    list.extend([Run(va), Run(va + by)]);
                }
                6 => list.push(Loop(va)),
                7 => list.push(Call(va)),
                8 => list.extend([Run(va), Bl(va ^ PAGE)]),
                9 => list.push(Ret(va)),
                10 | 11 => list.push(Do::Program(PROGRAMS[random.below(4) as usize])),
                _ => kernel_step(random, global, &mut list),
            }
        }
        list
    };
    let cpus = (0..cpus)
        .map(|_| (PROGRAMS[random.below(4) as usize], list(random)))
        .collect();
    let room = (8 + random.below(24) as usize, 4 + random.below(3) as usize);
    History { words, cpus, room }
}

/// Random histories, each in some orders: for three seconds, or as many as the environment says.
#[test]
fn no_vcpu_runs_what_it_may_not_in_random_histories() {
    let (first, seconds) = (number("ORDERS_FIRST"), number("ORDERS_SECONDS"));
    let end = Instant::now() + Duration::from_secs(seconds.unwrap_or(3));
    let mut at = number("ORDERS_AT").unwrap_or(first.unwrap_or(0) << 32);
    let first = at;
    let mut fault = None;
    while fault.is_none() && Instant::now() < end {
        let history = random(at);
        fault = search(&history, 0..8).map(|fault| (at, shrink(history, fault)));
        at += 1;
    }
    std::println!("{} histories", at - first);
    if let Some((at, fault)) = fault {
        panic!("history {at}, {fault}");
    }
}
