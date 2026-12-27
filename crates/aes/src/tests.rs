use std::vec::Vec;

use super::*;

const RAM: u64 = 0x1_0000_0000;
const SIZE: u64 = 1 << 30;

fn is_ram(at: u64, len: u64) -> bool {
    at.checked_sub(RAM)
        .is_some_and(|at| at <= SIZE && len <= SIZE - at)
}

fn engine() -> Engine {
    Engine::new(
        [1, 2, 3]
            .map(|name| Some(Key::new(name, &[name as u8; 32])))
            .into_iter()
            .chain([None])
            .collect::<Vec<_>>()
            .try_into()
            .unwrap_or_else(|_| unreachable!()),
    )
}

/// Writes words, of which no one but the last does more than wait for the next.
fn queue(engine: &mut Engine, words: &[u32]) -> Done {
    let mut done = Done::Here(0);
    for &word in words {
        assert_eq!(done, Done::Here(0));
        assert_eq!(engine.job(), None);
        let quick = engine.is_quick(at::QUEUE, word);
        done = engine.write(at::QUEUE, 4, word, is_ram);
        assert!(!quick || done == Done::Here(0) && engine.job.is_none());
    }
    done
}

/// What macOS writes before the data.
fn begun() -> Engine {
    let mut engine = engine();
    for (register, value) in [
        (at::STATUS, 0),
        (at::MASK, 0x3_effe),
        (at::LEVEL, 0x40),
        (at::CONTROL, BEGIN),
    ] {
        assert!(engine.is_quick(register, value));
        assert_eq!(engine.write(register, 4, value, is_ram), Done::Here(0));
    }
    queue(&mut engine, &[0x1181_0000, CHAIN, 1, 2, 3, 4]);
    engine
}

#[test]
fn a_session_of_macos_gives_its_data_a_flag_and_an_interrupt() {
    let mut engine = begun();
    let done = queue(&mut engine, &[0x5000_1000, 0x1_0001, 0x4000, 0x8000]);
    assert_eq!(done, Done::Here(0));
    let chain = [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0];
    let data = Job::Cipher {
        key: 0,
        encrypts: false,
        chain,
        from: RAM + 0x4000,
        to: RAM + 0x8000,
        len: 0x1000,
    };
    assert_eq!(engine.job(), Some(data));
    assert_eq!(engine.job(), None);
    queue(&mut engine, &[0x8000_0100]);
    assert_eq!(engine.read(at::FLAG, 4), Done::Here(0));
    queue(&mut engine, &[0x6000_0001, 0x761_0000]);
    assert_eq!(
        engine.job(),
        Some(Job::Store {
            chain,
            to: 0x1_0761_0000
        })
    );
    assert_eq!(queue(&mut engine, &[0x8800_0017]), Done::Line(true));
    assert_eq!(engine.read(at::STATUS, 4), Done::Here(DONE));
    assert!(!engine.is_quick(at::STATUS, DONE));
    assert_eq!(engine.write(at::STATUS, 4, DONE, is_ram), Done::Line(false));
    assert_eq!(engine.read(at::FLAG, 4), Done::Here(0x17));
    for (register, value) in [(at::CONTROL, END), (at::MASK, 0), (at::STATUS, 0)] {
        assert_eq!(engine.write(register, 4, value, is_ram), Done::Here(0));
    }
}

#[test]
fn a_key_that_comes_with_its_command_is_the_one_for_the_data_behind_it() {
    let mut engine = begun();
    let key = [0x1615_7e2b, 0xa6d2_ae28, 0x8815_f7ab, 0x3c4f_cf09];
    queue(&mut engine, &[0x1011_0000]);
    queue(&mut engine, &key);
    let done = queue(&mut engine, &[0x5000_0010, 0x1_0001, 0x4000, 0x8000]);
    assert_eq!(done, Done::Here(0));
    let Some(Job::Cipher {
        key: KEYS,
        encrypts: true,
        ..
    }) = engine.job()
    else {
        panic!("no job by the key")
    };
    assert!(engine.schedule(KEYS, true).is_some());
    let handed = engine.hand_over();
    let words = handed.writes().iter().map(|&(_, word)| word);
    let command = [0x1011_0000].into_iter().chain(key);
    assert!(words.take(5).eq(command));
}

#[test]
fn a_mask_hides_the_interrupt_and_shows_it_again() {
    let mut engine = begun();
    assert_eq!(queue(&mut engine, &[0x8800_0001]), Done::Line(true));
    for (mask, line) in [(0, false), (DONE, true), (!DONE, false), (u32::MAX, true)] {
        assert!(!engine.is_quick(at::MASK, mask));
        assert_eq!(engine.write(at::MASK, 4, mask, is_ram), Done::Line(line));
        assert_eq!(engine.read(at::MASK, 4), Done::Here(mask));
    }
    assert_eq!(engine.write(at::STATUS, 4, !DONE, is_ram), Done::Here(0));
    assert_eq!(engine.read(at::STATUS, 4), Done::Here(DONE));
}

#[test]
fn whatever_is_not_known_is_qemus_with_all_that_it_has_to_know_and_nothing_that_was_done() {
    let state = [
        (at::QUEUE, 0x1181_0000),
        (at::QUEUE, CHAIN),
        (at::QUEUE, 1),
        (at::QUEUE, 2),
        (at::QUEUE, 3),
        (at::QUEUE, 4),
    ];
    let mask = (at::MASK, 0x3_effe);
    // Words before the one that nobody knows, which stay, and that word.
    let commands: [(&[u32], u32, Why); 11] = [
        (&[], 0x1091_0000, Why::Name),
        (&[], 0x1491_0000, Why::Name),
        (&[], 0x1141_0000, Why::Word),
        // A key of 128 bits with a name, and one of 192 that comes with it.
        (&[], 0x1111_0000, Why::Word),
        (&[], 0x1051_0000, Why::Word),
        (&[], 0x3000_0000, Why::Word),
        (&[], 0x8000_0200, Why::Word),
        (&[0x5000_0011, 0x1_0001, 0x4000], 0x8000, Why::Length(0x11)),
        (&[0x5000_0020, 0x1_0001, 0x4000], 0x4010, Why::Over),
        (
            &[0x5000_4010, 0x1_0001, 0x4000],
            0x1_0000,
            Why::Length(0x4010),
        ),
        (&[0x5000_0020, 0x1_0000, 0x4000], 0x8000, Why::Place),
    ];
    for (words, last, why) in commands {
        let mut engine = begun();
        queue(&mut engine, &[0x5000_0010, 0x1_0001, 0x4000, 0x8000]);
        assert!(engine.job().is_some());
        queue(&mut engine, words);
        assert!(!engine.is_quick(at::QUEUE, last));
        assert_eq!(
            engine.write(at::QUEUE, 4, last, is_ram),
            Done::Passed,
            "{words:x?} {last:x}"
        );
        let first = words.first().copied().unwrap_or(last);
        assert_eq!(engine.refused(), Some((first, why)));
        assert_eq!(engine.job(), None);
        let handed = engine.hand_over();
        let held = words.iter().map(|&word| (at::QUEUE, word));
        assert!(
            handed
                .writes()
                .iter()
                .copied()
                .eq(state.into_iter().chain([mask]).chain(held)),
            "{handed:x?}"
        );
        assert!(engine.passes());
        assert_eq!(engine.read(at::STATUS, 4), Done::Passed);
        assert_eq!(engine.hand_over(), Handed::default());
    }
}

#[test]
fn an_interrupt_that_is_up_is_qemus_to_raise_with_the_last_flag() {
    let mut engine = begun();
    queue(&mut engine, &[0x8800_0017]);
    queue(&mut engine, &[0x8000_0118]);
    assert_eq!(engine.read(0x40, 4), Done::Passed);
    let handed = engine.hand_over();
    let [.., raised, flag, mask] = handed.writes() else {
        panic!("{handed:x?}")
    };
    assert_eq!(
        [*raised, *flag, *mask],
        [
            (at::QUEUE, 0x8800_0000),
            (at::QUEUE, 0x8000_0018),
            (at::MASK, 0x3_effe)
        ]
    );
}

#[test]
fn data_has_to_be_in_memory_to_its_last_byte() {
    for (from, to) in [
        (RAM + SIZE - 16, RAM),
        (RAM, RAM + SIZE - 16),
        (0xffff_ffff_fff0, RAM),
        (RAM - 16, RAM),
    ] {
        let mut engine = begun();
        let words = [
            0x5000_0020,
            ((from >> 32) << 16 | to >> 32) as u32,
            from as u32,
            to as u32,
        ];
        assert_eq!(queue(&mut engine, &words), Done::Passed);
        assert_eq!(engine.job(), None);
    }
}

#[test]
fn other_widths_and_machines_without_keys_are_qemus() {
    assert_eq!(begun().read(at::STATUS, 8), Done::Passed);
    assert_eq!(begun().write(at::MASK, 1, 0, is_ram), Done::Passed);
    let mut engine = Engine::new([const { None }; KEYS]);
    assert!(engine.passes());
    assert_eq!(engine.read(at::VERSION, 4), Done::Passed);
}

#[test]
fn data_without_a_key_or_a_beginning_is_qemus() {
    for words in [&[0x1181_0000][..], &[CHAIN, 1, 2, 3, 4], &[]] {
        let mut engine = engine();
        queue(&mut engine, words);
        assert_eq!(
            queue(&mut engine, &[0x5000_0010, 0x1_0001, 0x4000, 0x8000]),
            Done::Passed
        );
        assert_eq!(engine.refused(), Some((0x5000_0010, Why::Early)));
    }
}

/// Does a job with something in the cipher's place, which goes by all that the job says.
fn does(memory: &mut [u8], job: Job) {
    match job {
        Job::Cipher {
            key,
            encrypts,
            chain,
            from,
            to,
            len,
        } => {
            for n in 0..len as usize {
                let byte = memory[(from - RAM) as usize + n];
                memory[(to - RAM) as usize + n] =
                    byte.wrapping_mul(5) ^ chain[n % BLOCK] ^ (key as u8 * 2 + u8::from(encrypts));
            }
        }
        Job::Store { chain, to } => memory[(to - RAM) as usize..][..BLOCK].copy_from_slice(&chain),
    }
}

/// The accesses of any vCPUs, in the order in which they get the lock. The next one of them does a job that is left, or the one that left it
/// did it at once: nobody can tell. And at any moment QEMU's engine, which is a new one here, can go on from what it is told.
#[test]
fn a_job_that_waits_for_the_next_access_and_an_engine_that_changes_hands_show_in_nothing() {
    const PLACES: u32 = 8;
    let mut random = 0x9e37_79b9_7f4a_7c15u64;
    let mut any = |below: u32| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 32) as u32 % below
    };
    let (mut jobs, mut lines, mut held) = (0, 0, 0);
    for _ in 0..3000 {
        let (mut late, mut soon) = (engine(), engine());
        let fresh: Vec<u8> = (0..PLACES * 64).map(|n| (n * 7) as u8).collect();
        let (mut memory_late, mut memory_soon) = (fresh.clone(), fresh);
        let mut words = Vec::new();
        for _ in 0..any(120) {
            if words.is_empty() {
                let len = (any(4) + 1) * 16;
                let from = any(PLACES);
                let to = if any(3) == 0 {
                    from
                } else {
                    (from + 1 + any(PLACES - 1)) % PLACES
                };
                words = match any(7) {
                    6 => std::vec![GIVEN | (any(2) * ENCRYPTS), any(9), any(9), any(9), any(9)],
                    0 => std::vec![KEY | (any(3) + 1) << NAME | (any(2) * ENCRYPTS)],
                    1 => std::vec![CHAIN, any(256), any(256), any(256), any(256)],
                    2 if late.key.is_some() && late.chain.is_some() => {
                        std::vec![DATA | len, 0x1_0001, from * 64, to * 64]
                    }
                    3 if late.chain.is_some() => std::vec![STORE | 1, to * 64],
                    _ => std::vec![FLAG | (any(2) * INTERRUPTS) | any(512)],
                };
                words.reverse();
            }
            let (register, value) = match any(8) {
                0 => (at::STATUS, any(2) * DONE),
                1 => (at::MASK, [0, DONE, !DONE, 0x3_effe][any(4) as usize]),
                2 => (at::CONTROL, any(2) + 1),
                _ => (at::QUEUE, words.pop().unwrap_or(FLAG)),
            };
            if let Some(job) = late.job() {
                does(&mut memory_late, job);
            }
            assert_eq!(memory_late, memory_soon);
            for register in [at::STATUS, at::MASK, at::FLAG, at::STATE] {
                assert_eq!(late.read(register, 4), soon.read(register, 4));
            }
            let quick = late.is_quick(register, value);
            let done = late.write(register, 4, value, is_ram);
            assert_eq!(done, soon.write(register, 4, value, is_ram));
            assert!(done != Done::Passed);
            assert_eq!(quick, done == Done::Here(0) && !late.has_job());
            lines += u32::from(matches!(done, Done::Line(_)));
            if let Some(job) = soon.job() {
                does(&mut memory_soon, job);
                jobs += 1;
            }
        }
        late.job();
        held += u32::from(late.held != 0);
        let mut other = engine();
        let handed = late.hand_over();
        for &(register, value) in handed.writes() {
            assert!(!matches!(
                other.write(register, 4, value, is_ram),
                Done::Passed
            ));
            assert_eq!(other.job(), None);
        }
        let state = |engine: &Engine| {
            (
                engine.status,
                engine.mask,
                engine.flag & 0xff,
                engine.key,
                engine
                    .key
                    .filter(|key| key.1 == KEYS)
                    .and_then(|_| engine.given.as_ref().map(|given| given.0)),
                engine.chain,
                engine.words[..engine.held].to_vec(),
            )
        };
        assert_eq!(state(&other), state(&soon));
    }
    assert!(
        jobs > 5_000 && lines > 1_000 && held > 500,
        "{jobs} jobs, {lines} changes of the line, {held} in the middle of a command"
    );
}
