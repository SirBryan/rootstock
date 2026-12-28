//! A vCPU that needs room for a unit while another one is still in what it throws out.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::channel;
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
