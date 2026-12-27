//! `run-user` on programs made here, word by word, as a user would start it.
#![cfg(target_arch = "x86_64")]

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use by_hand::Translator;
use cache::store::{ALIGN, Kept, Room};
use linux_user::{Program, StdOs};
use run_user::{End, HWCAP, StoreFile, identity};
use runtime::{Hints, Host, NoPeek, Peek, Reach, Translate, Undone};
use state::{Cpu, Features, Plan, Vcpu};
use unit::{Ctx, Unit};

#[path = "../src/words.rs"]
#[expect(dead_code, reason = "the tests inside the crate use the rest")]
mod words;

use words::{add, b, ldr, str};

/// `movz xD, #value, lsl #(16 * half)`
const fn movz(d: u32, value: u32, half: u32) -> u32 {
    0xd280_0000 | half << 21 | value << 5 | d
}
const SVC: u32 = 0xd400_0001;

/// Where a program that can move is put: the start of the arena.
const BASE: u64 = 0x180_0000_0000;
/// In each segment, as in the file: the headers, then code, then data.
const CODE: u32 = 0x200;
const DATA: u32 = 0x800;
/// The guest's page, and so the size of a segment.
const PAGE: u32 = 0x4000;

const READ: u32 = 4;
const WRITE: u32 = 2;
const EXECUTE: u32 = 1;

/// The system calls.
const WRITE_CALL: u32 = 64;
const EXIT: u32 = 94;
const KILL: u32 = 129;
const MUNMAP: u32 = 215;
const MMAP: u32 = 222;
const MPROTECT: u32 = 226;

const IC_IVAU_X9: u32 = 0xd50b_7529;
const DSB_ISH: u32 = 0xd503_3b9f;
const ISB: u32 = 0xd503_3fdf;

/// A segment of one page.
struct Segment {
    rights: u32,
    code: Vec<u32>,
    data: Vec<u8>,
}

/// The address of what is `offset` from the start of a program that can move.
fn address(register: u32, offset: u32) -> [u32; 2] {
    assert!(offset < 0x1000, "more than ADD takes");
    [
        movz(register, (BASE >> 32) as u32, 2),
        add(register, register, offset),
    ]
}

fn call(number: u32) -> [u32; 2] {
    [movz(8, number, 0), SVC]
}

/// An ELF file with these segments, one after the other from `base` on, entered at the first's code.
fn elf(kind: u16, base: u64, segments: &[Segment]) -> Vec<u8> {
    let mut file = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    file.extend([kind, 183].map(u16::to_le_bytes).concat());
    file.extend(1u32.to_le_bytes());
    file.extend(
        [base + u64::from(CODE), 64, 0]
            .map(u64::to_le_bytes)
            .concat(),
    );
    file.extend(0u32.to_le_bytes());
    let count = segments.len() as u16;
    file.extend([64, 56, count, 64, 0, 0].map(u16::to_le_bytes).concat());
    let page = u64::from(PAGE);
    for (segment, offset) in segments.iter().zip((0..).step_by(PAGE as usize)) {
        file.extend([1, segment.rights].map(u32::to_le_bytes).concat());
        let at = base + offset;
        file.extend(
            [offset, at, at, page, page, page]
                .map(u64::to_le_bytes)
                .concat(),
        );
    }
    for (segment, start) in segments.iter().zip((0..).step_by(PAGE as usize)) {
        file.resize(start + CODE as usize, 0);
        file.extend(segment.code.iter().flat_map(|word| word.to_le_bytes()));
        assert!(file.len() <= start + DATA as usize);
        file.resize(start + DATA as usize, 0);
        file.extend(&segment.data);
        file.resize(start + PAGE as usize, 0);
    }
    file
}

/// Runs a file with these bytes. `name` is the test's.
#[expect(clippy::unwrap_used, reason = "a helper of the tests here")]
fn start(name: &str, file: &[u8], arguments: &[&str]) -> Output {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, file).unwrap();
    Command::new(env!("CARGO_BIN_EXE_run-user"))
        .arg(&path)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Runs a program that can move, with these segments.
fn run(name: &str, segments: &[Segment]) -> Output {
    start(name, &elf(3, 0, segments), &[])
}

/// Runs a program of this code and data, which it can't change.
fn run_code(name: &str, code: Vec<u32>, data: &[u8]) -> Output {
    let data = data.to_vec();
    let rights = READ | EXECUTE;
    run(name, &[Segment { rights, code, data }])
}

#[track_caller]
fn ended(output: &Output, status: i32, says: &str) {
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(status), "{errors}");
    assert!(errors.contains(says), "{errors}");
    assert_eq!(errors.is_empty(), says.is_empty(), "{errors}");
}

#[test]
fn a_program_writes_and_exits_with_its_status() {
    let code = [
        &[movz(0, 1, 0), movz(2, 6, 0)][..],
        &address(1, DATA),
        &call(WRITE_CALL),
        // The number of arguments is where SP points.
        &[ldr(0, 31)],
        &call(EXIT),
    ]
    .concat();
    let data = b"hello\n".to_vec();
    let rights = READ | EXECUTE;
    let file = elf(3, 0, &[Segment { rights, code, data }]);
    let output = start("writes", &file, &["one", "two words"]);
    ended(&output, 3, "");
    assert_eq!(output.stdout, b"hello\n");
}

/// Where most programs are linked to. macOS gives no process that address.
#[cfg(target_os = "linux")]
#[test]
fn a_program_of_fixed_addresses_runs_there() {
    let code = [&[movz(9, 0x40, 1), ldr(0, 9)][..], &call(EXIT)].concat();
    let data = Vec::new();
    let rights = READ | EXECUTE;
    let file = elf(2, 0x40_0000, &[Segment { rights, code, data }]);
    // The first byte of the file.
    ended(&start("fixed", &file, &[]), 0x7f, "");
}

#[test]
fn a_program_that_does_wrong_ends_with_arm_linuxs_signal() {
    let store = [&address(9, DATA)[..], &[str(0, 9)]].concat();
    for (name, code, signal, says) in [
        (
            "undefined",
            vec![0],
            4,
            "signal 4 at 0x18000000200, where 0x00000000 is undefined",
        ),
        ("brk", vec![0xd420_0000], 5, "signal 5 at 0x18000000200"),
        (
            "null",
            vec![ldr(0, 1)],
            11,
            "at 0x18000000200, accessing 0x0",
        ),
        (
            "own-code",
            store,
            11,
            "at 0x18000000208, accessing 0x18000000800",
        ),
        (
            "jump-out",
            vec![b(-0x1000)],
            11,
            "at 0x17fffffc200, accessing 0x17fffffc200",
        ),
        ("midr", vec![0xd538_0000], 4, "signal 4 at 0x18000000200"),
        (
            "kill",
            vec![movz(0, 1000, 0), movz(1, 6, 0), call(KILL)[0], SVC],
            6,
            "signal 6",
        ),
    ] {
        ended(&run_code(name, code, &[]), 128 + signal, says);
    }
}

#[test]
fn what_is_unmapped_is_gone() {
    let mmap = [
        movz(0, 0, 0),
        movz(1, PAGE, 0),
        movz(2, 3, 0),
        movz(3, 0x22, 0),
    ];
    // Exits with what it wrote there, or takes it away first and looks again.
    let code = |unmap| {
        [
            &mmap[..],
            &[movz(4, 0, 0), movz(5, 0, 0)],
            &call(MMAP),
            &[add(19, 0, 0), movz(9, 7, 0), str(9, 19), movz(1, PAGE, 0)],
            &if unmap {
                call(MUNMAP).to_vec()
            } else {
                Vec::new()
            },
            &[ldr(0, 19)],
            &call(EXIT),
        ]
        .concat()
    };
    ended(&run_code("mapped", code(false), &[]), 7, "");
    ended(
        &run_code("unmapped", code(true), &[]),
        139,
        "accessing 0x18f",
    );
}

/// The word `from` to `to`, both counted from the start of the program.
fn jump(from: u32, to: u32) -> u32 {
    b((to as i32 - from as i32) / 4)
}

/// The first page runs code on the second, changes it as `change` does, and runs it again. X9 is that
/// code's address, X10 the two words to put there, and X20 the page's address.
fn changed(name: &str, rights: u32, change: &[u32]) -> Output {
    let second = PAGE + CODE;
    let data = [
        (BASE + u64::from(second)).to_le_bytes(),
        // movz x0, #42; then to the end
        (u64::from(movz(0, 42, 0)) | u64::from(jump(second + 4, 0x700)) << 32).to_le_bytes(),
        (BASE + u64::from(PAGE)).to_le_bytes(),
    ]
    .concat();
    let mut code = [
        &address(19, DATA)[..],
        &[ldr(9, 19), add(19, 19, 8), ldr(10, 19)],
        &[add(19, 19, 8), ldr(20, 19)],
    ]
    .concat();
    let here = |code: &Vec<u32>| CODE + code.len() as u32 * 4;
    code.push(jump(here(&code), second));
    let back = here(&code);
    code.extend(change);
    code.push(jump(here(&code), second));
    code.resize((0x700 - CODE as usize) / 4, 0);
    code.extend(call(EXIT));
    let first = Segment {
        rights: READ | EXECUTE,
        code,
        data,
    };
    let second = Segment {
        rights,
        code: vec![movz(0, 1, 0), jump(second + 4, back)],
        data: Vec::new(),
    };
    run(name, &[first, second])
}

#[test]
fn code_that_changed_runs_as_it_is_now() {
    let announced = [str(10, 9), IC_IVAU_X9, DSB_ISH, ISB];
    ended(
        &changed("announced", READ | WRITE | EXECUTE, &announced),
        42,
        "",
    );

    let protect = |rights| {
        [
            &[add(0, 20, 0), movz(1, PAGE, 0), movz(2, rights, 0)][..],
            &call(MPROTECT),
        ]
        .concat()
    };
    // PROT_READ and PROT_WRITE, then PROT_READ and PROT_EXEC.
    let protected = [protect(3), vec![str(10, 9)], protect(5)].concat();
    ended(&changed("protected", READ | EXECUTE, &protected), 42, "");
}

/// The file grows by what is translated, so where it does not grow, nothing was.
#[test]
fn a_second_run_takes_its_code_from_the_translation_file() {
    let code = |status| {
        // From one unit to the next, through a page of its own.
        let mut code = vec![movz(1, 5, 0), jump(CODE + 4, PAGE + CODE)];
        code.resize(8, 0);
        code.extend([movz(0, status, 0)]);
        code.extend(call(EXIT));
        code
    };
    let program = |status| {
        let segment = |code| Segment {
            rights: READ | EXECUTE,
            code,
            data: Vec::new(),
        };
        let back = vec![movz(2, 6, 0), jump(PAGE + CODE + 4, CODE + 32)];
        elf(3, 0, &[segment(code(status)), segment(back)])
    };
    let directory = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let store = directory.join("kept.store");
    let _ = std::fs::remove_file(&store);
    let run = |status: u32| {
        let path = directory.join(format!("kept-{status}"));
        std::fs::write(&path, program(status)).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_run-user"))
            .arg("--store")
            .args([&store, &path])
            .output()
            .unwrap();
        ended(&output, status as i32, "");
        batches(&store)
    };
    let first = run(7);
    assert!(!first.is_empty());
    assert_eq!(run(7).len(), first.len(), "translated again");
    // Another program with the same second page.
    let both = run(8);
    assert!(both.len() > first.len());
    assert_eq!(run(7).len(), both.len());

    let file = File::options().write(true).open(&store).unwrap();
    for at in (0..first.len()).step_by(97) {
        let mut torn = first.clone();
        torn[at..].fill(0);
        file.write_all_at(&torn, FIRST).unwrap();
        run(7);
        let mut changed = first.clone();
        changed[at] ^= 0x10;
        file.write_all_at(&changed, FIRST).unwrap();
        run(7);
    }
}

/// Where a translation file of 1 GiB has its first batch: behind two heads, and 133 and 4096 blocks for the table.
const FIRST: u64 = 4231 * ALIGN as u64;

/// The batches in a translation file. They are few. No file has none.
fn batches(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    let read = |file: File| file.take(64 << 20).read_to_end(&mut bytes);
    if File::open(path).and_then(read).is_err() {
        return Vec::new();
    }
    let end = bytes.iter().rposition(|byte| *byte != 0).unwrap_or(0) + 1;
    bytes.truncate(end.next_multiple_of(ALIGN));
    bytes.split_off(bytes.len().min(FIRST as usize))
}

/// A program that calls a stub so often. Its pointer leads to a function that counts, or at first to one that puts that one's
/// address in its place and counts 10.
fn calls_a_stub(calls: u32, chooses: bool) -> Vec<u8> {
    // Words behind CODE, and the pointer, at the start of the other segment's data.
    const LOOP: usize = 2;
    const STUB: usize = 8;
    const CHOOSES: usize = 16;
    const CHOSEN: usize = 24;
    const TO_POINTER: u32 = 0x9000_0030; // adrp x16, 16 KiB ahead
    const RET: u32 = 0xd65f_03c0;
    let at = |word: usize| CODE + word as u32 * 4;
    let mut code = Vec::new();
    let mut put = |word: usize, words: &[u32]| {
        code.resize(word, 0);
        code.extend(words);
    };
    put(0, &[movz(0, 0, 0), movz(20, calls, 0)]);
    let looped = [
        0x9400_0000 | (STUB - LOOP) as u32, // bl stub
        0xf100_0694,                        // subs x20, x20, #1
        0x54ff_ffc1,                        // b.ne, to the bl
    ];
    put(LOOP, &looped);
    put(LOOP + looped.len(), &call(EXIT));
    put(
        STUB,
        &[TO_POINTER, ldr(16, 16) | (DATA / 8) << 10, 0xd61f_0200],
    ); // br x16
    put(CHOOSES, &address(17, at(CHOSEN)));
    let replaces = [
        TO_POINTER,
        str(17, 16) | (DATA / 8) << 10,
        add(0, 0, 10),
        RET,
    ];
    put(CHOOSES + 2, &replaces);
    put(CHOSEN, &[add(0, 0, 1), RET]);
    let pointer = BASE + u64::from(at(if chooses { CHOOSES } else { CHOSEN }));
    elf(
        3,
        0,
        &[
            Segment {
                rights: READ | EXECUTE,
                code,
                data: Vec::new(),
            },
            Segment {
                rights: READ | WRITE,
                code: Vec::new(),
                data: pointer.to_le_bytes().to_vec(),
            },
        ],
    )
}

/// Runs a program three times with one translation file: how each run ended, and how many units it had to make again.
#[expect(clippy::unwrap_used, reason = "a helper of the tests here")]
fn made_again<T: Translate>(
    name: &str,
    file: &[u8],
    translator: impl Fn(Plan) -> T,
) -> [(End, u64); 3] {
    let program = Program {
        file,
        path: b"/program",
        arguments: &[b"program"],
        environment: &[],
    };
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_file(&path);
    let plan = Plan::new(Features::default());
    [(); 3].map(|()| {
        let store = StoreFile::open(&path).unwrap();
        let identity = identity(&Translator::new(plan.clone()), HWCAP);
        let kept = Kept::open(&store, identity, Room::of(8 << 20));
        run_user::run_then(
            &program,
            HWCAP,
            &mut StdOs::new().unwrap(),
            &mut translator(plan.clone()),
            &plan,
            Some(&kept),
            |cache| cache.tally().tagged,
        )
        .unwrap()
    })
}

/// A library may choose a function at the first call: until then the pointer leads to another one, which replaces it. The
/// unit made at that call knows the first, and the file is to have one that knows the second.
#[test]
fn the_translation_file_has_the_pointer_that_a_library_chose_at_its_first_call() {
    let file = calls_a_stub(9, true);
    let runs = made_again("pointer.store", &file, Translator::new);
    assert_eq!(runs, [1, 0, 0].map(|again| (End::Status(10 + 8), again)));
}

/// Translates as [`Translator`] where no pointer can be read until the program has: its page comes with the first access.
struct Blind {
    translator: Translator,
    stubs: u32,
}

impl Translate for Blind {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) -> bool {
        // adrp x16
        self.stubs += u32::from(words[entry as usize] & 0x9f00_001f == 0x9000_0010);
        let peek = if self.stubs < 2 { &mut NoPeek } else { peek };
        self.translator
            .translate(words, entry, ctx, hints, peek, out)
    }

    fn goes_on(&self, word: u32, ctx: Ctx) -> bool {
        self.translator.goes_on(word, ctx)
    }

    fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
        self.translator.operate(number, cpu, word);
    }

    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), Undone> {
        self.translator.access(number, vcpu, word, host)
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        self.translator.reach(vcpu, word)
    }
}

/// The unit made before is not to stay in the file, or each start makes it again, and all that lies in one unit with it there. So
/// that holds for a stub that is called once, too.
#[test]
fn the_translation_file_has_the_pointer_whose_page_came_with_the_first_call() {
    for calls in [1u8, 9] {
        let file = calls_a_stub(calls.into(), false);
        let runs = made_again("blind.store", &file, |plan| Blind {
            translator: Translator::new(plan),
            stubs: 0,
        });
        let expected = [1, 0, 0].map(|again| (End::Status(calls), again));
        assert_eq!(runs, expected, "{calls} calls");
    }
}

/// The code for another CPU may be instructions that this one has not, or registers it does not move, and that for
/// a machine with macOS has other ARM registers in the host's.
#[test]
fn units_made_for_another_plan_are_not_taken_from_the_translation_file() {
    let mut code = vec![movz(0, 7, 0)];
    code.extend(call(EXIT));
    let segment = Segment {
        rights: READ | EXECUTE,
        code,
        data: Vec::new(),
    };
    let file = elf(3, 0, &[segment]);
    let program = Program {
        file: &file,
        path: b"/program",
        arguments: &[b"program"],
        environment: &[],
    };
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("features.store");
    let _ = std::fs::remove_file(&path);
    // How many bytes a run adds.
    let run = |plan: &Plan| {
        let store = StoreFile::open(&path).unwrap();
        let before = batches(&path).len();
        let mut translator = Translator::new(plan.clone());
        let kept = Kept::open(&store, identity(&translator, HWCAP), Room::of(8 << 20));
        let mut os = StdOs::new().unwrap();
        let end = run_user::run(&program, HWCAP, &mut os, &mut translator, plan, Some(&kept));
        assert!(matches!(end, Ok(End::Status(7))), "{end:?}");
        drop(kept);
        batches(&path).len() - before
    };
    // The program uses none of them, so any host runs it with these.
    let sets = [
        Features::default(),
        Features::SHA,
        Features::GFNI,
        Features::SHA.with(Features::GFNI),
    ];
    let plans = [sets.map(Plan::new), sets.map(Plan::for_macos)];
    for plan in plans.as_flattened() {
        assert!(run(plan) > 0, "{plan:?}: taken from another's");
    }
    for plan in plans.as_flattened() {
        assert_eq!(run(plan), 0, "{plan:?}: not found again");
    }
}

#[test]
fn what_is_no_program_is_said_to_be_none() {
    ended(&start("text", b"#!/bin/sh\n", &[]), 125, "not an ELF file");
    let missing = Command::new(env!("CARGO_BIN_EXE_run-user"))
        .arg("/nonexistent/program")
        .output()
        .unwrap();
    ended(&missing, 125, "/nonexistent/program");
    let none = Command::new(env!("CARGO_BIN_EXE_run-user"))
        .output()
        .unwrap();
    ended(&none, 125, "usage");
}
