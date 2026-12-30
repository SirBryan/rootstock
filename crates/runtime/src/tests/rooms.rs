//! A vCPU that needs room for a unit while another one is still in what it throws out.

use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering::SeqCst;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{TryRecvError, channel};
use std::thread;
use std::time::Duration;

use super::*;

/// More of it than there is room for.
const PROGRAM: [u32; 18] = {
    let mut words = [word(ADD, 1, 1); 18];
    words[17] = word(SVC, 2, 0);
    words
};

#[test]
fn a_vcpu_that_makes_room_waits_as_long_as_another_is_in_the_code_that_goes() {
    let setup = Setup {
        program: &PROGRAM,
        limit: 1,
        code: 64 * 4,
        device: false,
        ..DEVICE
    };
    ready(setup, None, |machine, vcpu, runtime, translator| {
        let cache = machine.cache;
        let (call, called) = channel();
        machine.calls = Some(call);
        cache.quiet(1);
        let times = thread::scope(|scope| {
            let other = scope.spawn(move || {
                // Its interrupt takes a while to come.
                let lets_go = |()| {
                    thread::sleep(Duration::from_millis(2));
                    cache.quiet(1);
                };
                called.iter().map(lets_go).count()
            });
            let run = || runtime.run(vcpu, machine, translator);
            let stopped = catch_unwind(AssertUnwindSafe(run));
            // Or the other one would wait for a call for ever.
            machine.calls = None;
            assert_eq!(stopped.unwrap(), Stopped::Left);
            other.join().unwrap()
        });
        assert_eq!(Some(&seen(&vcpu.cpu)), machine.expected.last());
        assert!(times > 0, "there was room for all");
    });
}

/// Each vCPU that wants room calls all others, so that they let go, and some of those want room too.
#[test]
fn a_vcpu_that_is_called_while_it_makes_room_throws_out_no_more_for_that() {
    let setup = Setup {
        program: &PROGRAM,
        limit: 1,
        code: 1 << 18,
        device: false,
        ..DEVICE
    };
    ready(setup, None, |machine, vcpu, runtime, translator| {
        let (cache, at) = (machine.cache, Stubs(machine.stubs.0));
        let unit = Unit {
            code: vec![NOP],
            entries: vec![EntryPoint { word: 0, host: 0 }],
            used: core::iter::once(0..1).collect(),
            ..Unit::default()
        };
        let unit = Image::new(&unit, &[0]).unwrap();
        // The other vCPU may be in any of them until it is quiet, so nothing gets free.
        let place = |n: u64| {
            let key = Key {
                frame: FRAME + n * cache::PAGE,
                va_page: PAGE + n * cache::PAGE,
                ctx: Ctx(0),
            };
            cache.place(key, cache.now(), None, &unit, &at)
        };
        cache.quiet(1);
        let is_full = |&n: &u64| matches!(place(n), Err(PlaceError::Full(1..)));
        let full = (1..1 << 16).find(is_full).unwrap();
        let gone = || {
            let tally = cache.tally();
            tally.gone_for_notes + tally.gone_for_code
        };
        let before = gone();
        let (call, called) = channel();
        machine.calls = Some(call);
        thread::scope(|scope| {
            scope.spawn(move || {
                // Until all is done that can be without it, and nobody calls it any more.
                while called.recv_timeout(Duration::from_millis(200)).is_ok() {}
                while called.try_recv() != Err(TryRecvError::Disconnected) {
                    cache.quiet(1);
                }
            });
            let run = || runtime.run(vcpu, machine, translator);
            let stopped = catch_unwind(AssertUnwindSafe(run));
            machine.calls = None;
            assert_eq!(stopped.unwrap(), Stopped::Left);
        });
        assert_eq!(Some(&seen(&vcpu.cpu)), machine.expected.last());
        let went = gone() - before;
        assert!(machine.asked > 8, "it was called while it made room");
        assert!(went <= full / 32, "{went} of {full} pages went");
    });
}

/// What the other vCPU does each time that it is called.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Other {
    /// It lets go.
    LetsGo,
    /// It lets go, and takes what room there is for units of its own.
    Takes,
}

/// How often a vCPU has to ask for the code of the first of some words, which it goes to in turns, as a kernel lets another thread run at an
/// interrupt. It is called each time that anybody asks.
fn asks(
    words: &[u64],
    (machine, vcpu): (&mut Machine<'_>, &mut Vcpu),
    (runtime, translator): (&mut Runtime<'_>, &mut Translator),
) -> usize {
    const MOST: usize = 2000;
    for turn in 0..MOST {
        let word = words[turn % words.len()];
        vcpu.cpu.pc = PAGE + 4 * word;
        let space = machine.space(vcpu);
        runtime.settle(space);
        match runtime.code(vcpu, machine, translator, false, &mut None) {
            Ok(Ok(Start::Later)) => {}
            Ok(Ok(_)) if word == words[0] => return turn / words.len() + 1,
            Ok(Ok(_)) => {}
            _ => return MOST + 1,
        }
    }
    MOST
}

/// How often a vCPU has to ask for the code of the first of some words, that it goes to in turns, as a kernel has another thread go on at an
/// interrupt: it is called each time that anybody asks.
fn turns(words: &[u64], other: Other) -> usize {
    let setup = Setup {
        program: &PROGRAM,
        limit: 1,
        code: 1 << 18,
        device: false,
        ..DEVICE
    };
    ready(setup, None, |machine, vcpu, runtime, translator| {
        let (cache, at) = (machine.cache, machine.stubs.0);
        let unit = Unit {
            code: vec![NOP],
            entries: vec![EntryPoint { word: 0, host: 0 }],
            used: core::iter::once(0..1).collect(),
            ..Unit::default()
        };
        let unit = Image::new(&unit, &[0]).unwrap();
        let of = |n: u64| Key {
            frame: FRAME + n * cache::PAGE,
            va_page: PAGE + n * cache::PAGE,
            ctx: Ctx(0),
        };
        cache.quiet(1);
        let mut next = 1;
        let mut fills = move || {
            while cache
                .place(of(next), cache.now(), None, &unit, &Stubs(at))
                .is_ok()
            {
                next += 1;
            }
        };
        fills();
        cache.quiet(1);
        let (call, called) = channel();
        machine.calls = Some(call);
        let is_over = &AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(move || {
                while !is_over.load(SeqCst) {
                    let is_called = called.try_recv().is_ok();
                    // It runs all the time, and lets go whenever the wait of the first one has it.
                    cache.quiet(1);
                    if is_called && other == Other::Takes {
                        fills();
                    }
                }
            });
            let mut asks = || asks(words, (machine, vcpu), (runtime, translator));
            let turns = catch_unwind(AssertUnwindSafe(&mut asks));
            is_over.store(true, SeqCst);
            turns.unwrap()
        })
    })
}

/// What it has done for that is not lost as it goes back to the guest, nor all taken by others. So the guest gets on, however often it is
/// interrupted.
#[test]
fn a_vcpu_that_is_called_all_the_time_has_its_code_after_a_few_turns() {
    for words in [&[3][..], &[3, 5], &[3, 5, 7, 9]] {
        for other in [Other::LetsGo, Other::Takes] {
            let turns = turns(words, other);
            assert!(
                turns <= 8,
                "{turns} for {} addresses, the other {other:?}",
                words.len()
            );
        }
    }
}
