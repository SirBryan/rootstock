//! Many system calls from one place of a program, on both kinds of host. On an arm64 one all but the first go by a stub.
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

mod made;

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use made::words::add;
use made::{DATA, EXECUTE, READ, Segment, call, elf, ended, movz, start};

const WRITE: u32 = 64;
const EXIT: u32 = 94;
const KILL: u32 = 129;
const CLONE: u32 = 220;
const BASE: u64 = 0x40_0000;

/// `eor xD, xD, xM`
const fn eor(d: u32, m: u32) -> u32 {
    0xca00_0000 | m << 16 | d << 5 | d
}
/// `subs xN, xN, #1`
const fn count_down(n: u32) -> u32 {
    0xf100_0400 | n << 5 | n
}
/// `b.ne`, by so many words.
const fn b_ne(words: i32) -> u32 {
    0x5400_0001 | (words as u32 & 0x7_ffff) << 5
}
const fn cbnz(t: u32, words: i32) -> u32 {
    0xb500_0000 | (words as u32 & 0x7_ffff) << 5 | t
}

fn program(code: Vec<u32>) -> Vec<u8> {
    let data = b"x".to_vec();
    let rights = READ | EXECUTE;
    elf(2, BASE, &[Segment { rights, code, data }])
}

/// Writes a byte so many times. Every register has something else in it, and the program ends with 9 if a call has changed
/// one, and with 7 otherwise.
fn writes(times: u32) -> Vec<u8> {
    const COUNT: u32 = 21;
    const ALL: u32 = 22;
    const FLAGS: u32 = 23;
    const STACK: u32 = 24;
    const THREAD: u32 = 25;
    const VECTORS: [u32; 6] = [0, 7, 8, 15, 16, 31];
    let mut code: Vec<u32> = (3..31).map(|n| movz(n, 0x1100 + n, n % 4)).collect();
    code.extend([
        movz(1, (BASE >> 16) as u32, 1),
        add(1, 1, DATA),
        movz(2, 1, 0),
        movz(8, WRITE, 0),
        movz(FLAGS, 0xa000, 1),
        add(STACK, 31, 0),
        // msr tpidr_el0, xT
        0xd51b_d040 | THREAD,
        movz(COUNT, times & 0xffff, 0),
        // movk xT, #, lsl #16
        0xf2a0_0000 | (times >> 16) << 5 | COUNT,
    ]);
    // dup vD.2d, xD, for the other lane's sake
    code.extend(VECTORS.map(|n| 0x4e08_0c00 | ((n + 5) % 12) << 5 | n));
    let others = || {
        (1..31)
            .filter(|n| ![COUNT, ALL].contains(n))
            .map(|n| eor(0, n))
    };
    code.push(movz(0, 0, 0));
    code.extend(others());
    code.push(add(ALL, 0, 0));
    let mut wrong = Vec::new();
    let turn = code.len();
    // msr nzcv, xT
    code.extend([movz(0, 1, 0), 0xd51b_4200 | FLAGS, 0xd400_0001]);
    // The call gave 1. eor x0, x0, #1
    code.push(0xd240_0000);
    code.extend(others());
    code.push(eor(0, ALL));
    let mut check = |code: &mut Vec<u32>| {
        wrong.push(code.len());
        code.push(0);
    };
    check(&mut code);
    code.extend([0xd53b_4200, eor(0, FLAGS)]);
    check(&mut code);
    code.extend([add(0, 31, 0), eor(0, STACK)]);
    check(&mut code);
    code.extend([0xd53b_d040, eor(0, THREAD)]);
    check(&mut code);
    for n in VECTORS {
        // umov x0, vN.d[lane]
        for lane in [0x4e08_3c00, 0x4e18_3c00] {
            code.extend([lane | n << 5, eor(0, (n + 5) % 12)]);
            check(&mut code);
        }
    }
    code.push(count_down(COUNT));
    code.push(b_ne(turn as i32 - code.len() as i32));
    code.push(movz(0, 7, 0));
    code.extend(call(EXIT));
    let end = code.len();
    code.push(movz(0, 9, 0));
    code.extend(call(EXIT));
    for at in wrong {
        code[at] = cbnz(0, (end - at) as i32);
    }
    program(code)
}

/// Signals come all the time, to the program's code, to a stub, and to what is behind it. Some stop the whole process
/// for a while. No call is lost or done twice.
#[test]
fn a_call_that_is_interrupted_is_done_once() {
    // Where the host gives the program a CPU at once and the sender none, it is through before many have come.
    let (mut sent, mut turns) = (0, 0);
    while sent <= 100 {
        sent += signals_while_it_writes();
        turns += 1;
        assert!(turns < 50, "{sent} signals");
    }
}

/// How many were sent to one run of the program.
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a helper of the test above"
)]
fn signals_while_it_writes() -> u32 {
    const TIMES: u32 = 100_000;
    let file = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("interrupted");
    std::fs::write(&file, writes(TIMES)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_run-user"))
        .arg(&file)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        out.read_to_end(&mut bytes).map(|_| bytes)
    });
    let number = child.id() as i32;
    let send = |signal| {
        // SAFETY: the child isn't waited for yet, so the number is still its own.
        unsafe { libc::kill(number, signal) };
    };
    let mut sent = 0u32;
    let begun = Instant::now();
    while !reader.is_finished() {
        if begun.elapsed() > Duration::from_mins(1) {
            child.kill().unwrap();
            panic!("the program goes round and round, after {sent} signals");
        }
        send(libc::SIGURG);
        if sent.is_multiple_of(64) {
            send(libc::SIGSTOP);
            send(libc::SIGCONT);
        }
        sent += 1;
        std::thread::sleep(Duration::from_micros(u64::from(sent % 7)));
    }
    let written = reader.join().unwrap().unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(7), "a register changed");
    assert_eq!(written.len(), TIMES as usize);
    sent
}

/// The second time around the program ends inside the call.
#[test]
fn a_program_can_end_in_a_call_that_was_done_before() {
    // The first call asks for signal 0, which says that the process is there.
    let code = vec![
        movz(19, 0, 0),
        movz(8, KILL, 0),
        movz(0, 1000, 0),
        add(1, 19, 0),
        0xd400_0001,
        movz(19, 6, 0),
        0x1400_0000 | (-5i32 as u32 & 0x03ff_ffff),
    ];
    let output = start("ends", &program(code), &[]);
    ended(&output, 128 + 6, "signal 6 at 0x4002");
}

/// `run-user` has one process and one thread, so a `fork` is refused each time, and the program goes on.
#[test]
fn a_fork_is_refused_wherever_it_comes_from() {
    let code = [
        &[movz(19, 3, 0), movz(20, 0, 0)][..],
        &[movz(0, 17, 0), movz(1, 0, 0)],
        &call(CLONE),
        // add x20, x20, x0
        &[0x8b00_0294, count_down(19), b_ne(-6)],
        // neg x0, x20
        &[0xcb14_03e0],
        &call(EXIT),
    ]
    .concat();
    let output = start("forks", &program(code), &[]);
    assert_eq!(output.status.code(), Some(3 * 38), "ENOSYS each time");
}
