//! A vCPU that needs room for a unit while another one is still in what it throws out.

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
