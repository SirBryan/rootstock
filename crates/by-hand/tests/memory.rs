//! Loads and stores done by hand: what a device sees of them, and what one that fails leaves behind.

use runtime::{Access, Memory, Undone};
use state::Vcpu;

const DEVICE: u64 = 0x1000;

/// An access: the address, the bytes, and what is written.
type Seen = (u64, usize, Option<u128>);

/// A device of a page: it notes every access, and each byte reads as the low one of its address.
#[derive(Default)]
struct Device {
    /// What each exchange finds, one after the other, as if other vCPUs wrote in between. Then none can
    /// be done any more, as on a device.
    found: Vec<u128>,
    seen: Vec<Seen>,
    /// Others are kept out.
    is_alone: bool,
    /// It is memory, and no device.
    is_plain: bool,
}

fn inside(va: u64, len: usize) -> Result<(), u64> {
    let mut bytes = va..va + len as u64;
    bytes
        .find(|va| va >> 12 != DEVICE >> 12)
        .map_or(Ok(()), Err)
}

impl Memory for Device {
    fn read(&mut self, _: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        inside(va, to.len())?;
        self.seen.push((va, to.len(), None));
        for (n, byte) in (0..).zip(to) {
            *byte = (va + n) as u8;
        }
        Ok(())
    }

    fn write(&mut self, _: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        inside(va, from.len())?;
        let mut value = [0; 16];
        value[..from.len()].copy_from_slice(from);
        let value = u128::from_le_bytes(value);
        self.seen.push((va, from.len(), Some(value)));
        Ok(())
    }

    fn read_words(&mut self, vcpu: &Vcpu, va: u64, to: &mut [u8; 8]) -> Result<(), u64> {
        if self.is_plain {
            return self.read(vcpu, va, to);
        }
        let (first, second) = to.split_at_mut(4);
        self.read(vcpu, va, first)?;
        self.read(vcpu, va + 4, second)
    }

    fn write_words(&mut self, vcpu: &Vcpu, va: u64, from: &[u8; 8]) -> Result<(), u64> {
        if self.is_plain {
            return self.write(vcpu, va, from);
        }
        self.write(vcpu, va, &from[..4])?;
        self.write(vcpu, va + 4, &from[4..])
    }

    fn exchange(
        &mut self,
        _: &Vcpu,
        va: u64,
        bytes: usize,
        _: u128,
        new: u128,
    ) -> Result<u128, Undone> {
        if self.found.is_empty() {
            return Err(Undone::Unknown);
        }
        self.seen.push((va, bytes, Some(new)));
        Ok(self.found.remove(0))
    }

    fn is_kept_alone(&mut self) -> bool {
        core::mem::replace(&mut self.is_alone, true)
    }

    fn let_others_in(&mut self) {
        self.is_alone = false;
    }
}

/// Does `word` with X2 and SP at `at` and X`n` = 0x101 * `n` otherwise. Returns what the device saw.
fn done(word: u32, at: u64) -> (Vcpu, Vec<Seen>, Result<(), Undone>) {
    all_done(&[word], at, &[])
}

/// The same for several instructions, up to the first that fails, and with `found` for the exchanges.
fn all_done(words: &[u32], at: u64, found: &[u128]) -> (Vcpu, Vec<Seen>, Result<(), Undone>) {
    let found = found.to_vec();
    done_on(
        Device {
            found,
            ..Device::default()
        },
        words,
        at,
    )
}

fn done_on(mut device: Device, words: &[u32], at: u64) -> (Vcpu, Vec<Seen>, Result<(), Undone>) {
    let mut vcpu = Vcpu::RESET;
    for (n, x) in (0..).zip(&mut vcpu.cpu.x) {
        *x = 0x101 * n;
    }
    (vcpu.cpu.x[2], vcpu.cpu.sp) = (at, at);
    vcpu.cpu.pc = DEVICE;
    let done = words
        .iter()
        .try_for_each(|&word| by_hand::access(&mut vcpu, word, &mut device));
    (vcpu, device.seen, done)
}

#[test]
fn a_device_sees_one_access_of_its_size_for_each_element() {
    let read = |at, bytes| (DEVICE + at, bytes, None);
    let write = |at, bytes, value| (DEVICE + at, bytes, Some(value));
    for (word, seen) in [
        // ldr w1, [x2]; ldrb w1, [x2]; ldrh w1, [x2]; ldr x1, [x2]
        (0xb940_0041, &[read(0, 4)][..]),
        (0x3940_0041, &[read(0, 1)]),
        (0x7940_0041, &[read(0, 2)]),
        (0xf940_0041, &[read(0, 8)]),
        // ldr w0, .+8
        (0x1800_0040, &[read(8, 4)]),
        // str w1, [x2]; str xzr, [x2]; stlr w1, [x2]
        (0xb900_0041, &[write(0, 4, 0x101)]),
        (0xf900_005f, &[write(0, 8, 0)]),
        (0x889f_fc41, &[write(0, 4, 0x101)]),
        // ldp x0, x1, [sp], #16; stp w1, w3, [x2]
        (0xa8c1_07e0, &[read(0, 16)]),
        (0x2900_0c41, &[write(0, 4, 0x101), write(4, 4, 0x303)]),
        // stp x1, x3, [x2]
        (0xa900_0c41, &[write(0, 16, 0x303 << 64 | 0x101)]),
        // ldr q0, [x2]
        (0x3dc0_0040, &[read(0, 16)]),
        // ld2 {v31.2s, v0.2s}, [x2]
        (
            0x0c40_885f,
            &[read(0, 4), read(4, 4), read(8, 4), read(12, 4)],
        ),
        // prfm pldl1keep, [x2]
        (0xf980_0040, &[]),
    ] {
        let (_, saw, done) = done(word, DEVICE);
        assert_eq!((done, &saw[..]), (Ok(()), seen), "{word:08x}");
    }
}

/// A device is told of each word. In memory no other vCPU may see one without the other, where ARM promises both at once.
#[test]
fn two_words_are_one_access_inside_16_bytes_of_memory_and_two_of_a_device() {
    // ldp w1, w3, [x2]; ldpsw x1, x3, [x2]; stp w1, w3, [x2]
    for (word, value) in [
        (0x2940_0c41, None),
        (0x6940_0c41, None),
        (0x2900_0c41, Some([0x101, 0x303])),
    ] {
        for (is_plain, at) in [false, true]
            .into_iter()
            .flat_map(|is_plain| [0, 4, 6, 8, 12].map(|at| (is_plain, at)))
        {
            let device = Device {
                is_plain,
                ..Device::default()
            };
            let (vcpu, saw, done) = done_on(device, &[word], DEVICE + at);
            let first = |value: [u128; 2]| value[0];
            let second = |value: [u128; 2]| value[1];
            let seen = if is_plain && at <= 8 {
                vec![(DEVICE + at, 8, value.map(|[low, high]| high << 32 | low))]
            } else {
                vec![
                    (DEVICE + at, 4, value.map(first)),
                    (DEVICE + at + 4, 4, value.map(second)),
                ]
            };
            assert_eq!((done, saw), (Ok(()), seen), "{word:08x} at {at}");
            if value.is_none() {
                let word = |at: u64| (0..4).fold(0, |all, n| all | (at + n) << (8 * n));
                assert_eq!([vcpu.cpu.x[1], vcpu.cpu.x[3]], [word(at), word(at + 4)]);
            }
        }
    }
}

#[test]
fn sixteen_bytes_that_are_not_aligned_are_two_accesses() {
    // ldp x0, x1, [x2]; stp x1, x3, [x2]
    for (word, values) in [(0xa940_0440, None), (0xa900_0c41, Some([0x101, 0x303]))] {
        let (_, saw, done) = done(word, DEVICE + 8);
        let half = |n: u64| {
            (
                DEVICE + 8 + 8 * n,
                8,
                values.map(|values| values[n as usize]),
            )
        };
        assert_eq!((done, saw), (Ok(()), vec![half(0), half(1)]), "{word:08x}");
    }
}

#[test]
fn a_register_that_is_base_and_data_ends_as_the_data() {
    // ldr x2, [x2]
    let (vcpu, _, done) = done(0xf940_0042, DEVICE + 8);
    assert_eq!((vcpu.cpu.x[2], done), (0x0f0e_0d0c_0b0a_0908, Ok(())));
}

#[test]
fn the_second_half_of_a_pair_faults_before_any_register_changes() {
    let end = DEVICE + 0x1000;
    // ldp x0, x1, [sp], #16; then stp x29, x30, [sp, #-16]!, from where its second half is behind it
    for (word, at, write) in [(0xa8c1_07e0, end - 8, false), (0xa9bf_7bfd, end + 8, true)] {
        let (vcpu, seen, done) = done(word, at);
        assert_eq!(done, Err(Undone::Fault(Access { va: end, write })));
        assert_eq!(seen.len(), 1, "the first half was done");
        assert_eq!((vcpu.cpu.x[0], vcpu.cpu.x[1], vcpu.cpu.sp), (0, 0x101, at));
    }
}

#[test]
fn what_is_not_known_or_not_aligned_accesses_nothing() {
    let write = false;
    let va = DEVICE + 14;
    let unaligned = Undone::Unaligned(Access { va, write });
    let store = Undone::Unaligned(Access { va, write: true });
    // ldar w1, [x2]; ldxr w1, [x2]; stxr w3, w4, [x2]; cas w1, w3, [x2]
    // ld64b x0, [x2]; add x0, x0, x0
    for (word, error) in [
        (0x88df_fc41, unaligned),
        (0x885f_7c41, unaligned),
        (0x8803_7c44, store),
        (0x88a1_7c43, unaligned),
        (0xf83f_d040, Undone::Unknown),
        (0x8b00_0000, Undone::Unknown),
    ] {
        let (_, seen, done) = done(word, va);
        assert_eq!((done, seen.len()), (Err(error), 0), "{word:08x}");
    }
}

#[test]
fn an_atomic_is_an_exchange_again_and_again_until_nobody_was_faster() {
    let exchange = |new| (DEVICE, 8, Some(new));
    // ldadd x1, x3, [x2]
    let (vcpu, seen, done) = all_done(&[0xf821_0043], DEVICE, &[5, 9, 9]);
    assert_eq!((vcpu.cpu.x[3], done), (9, Ok(())));
    let each = [exchange(0x101), exchange(5 + 0x101), exchange(9 + 0x101)];
    assert_eq!(seen, each);
    // cas x1, x3, [x2]: one, whatever it finds.
    let (vcpu, seen, done) = all_done(&[0xc8a1_7c43], DEVICE, &[7]);
    assert_eq!((vcpu.cpu.x[1], done), (7, Ok(())));
    assert_eq!(seen, [exchange(0x303)]);
}

#[test]
fn a_store_exclusive_stores_only_where_and_what_was_loaded() {
    // ldxr x1, [x2]; stxr w3, x4, [x2]; the same again
    let pair = [0xc85f_7c41, 0xc803_7c44];
    let there = 0x0706_0504_0302_0100;
    for (words, found, status) in [
        (&pair[..], &[there][..], 0),
        (&pair, &[there + 1], 1),
        (&pair[1..], &[there], 1),
        // The first store has closed the monitor.
        (&[pair[0], pair[1], pair[1]], &[there, there], 1),
    ] {
        let (vcpu, seen, done) = all_done(words, DEVICE, found);
        assert_eq!((vcpu.cpu.x[3], done), (status, Ok(())), "{words:x?}");
        assert_eq!(vcpu.cpu.excl_addr, u64::MAX);
        let stored = seen.iter().filter(|(.., value)| value.is_some());
        assert_eq!(stored.count(), found.len(), "it faults as a store does");
    }
}

#[test]
fn a_store_exclusive_with_something_between_stores_only_once_others_were_kept_out() {
    // ldxr x1, [x2]; stxr w3, x4, [x2]
    let [load, store] = [0xc85f_7c41, 0xc803_7c44];
    let there = 0x0706_0504_0302_0100;
    let mut vcpu = Vcpu::RESET;
    let mut device = Device::default();
    vcpu.cpu.x[2] = DEVICE;
    vcpu.cpu.x[4] = 5;
    let mut pair = |device: &mut Device| {
        by_hand::access(&mut vcpu, load, device).unwrap();
        vcpu.cpu.come_between();
        by_hand::access(&mut vcpu, store, device).unwrap();
        assert_eq!(vcpu.cpu.excl_addr, u64::MAX);
        vcpu.cpu.x[3]
    };
    let exchange = |new| (DEVICE, 8, Some(new));
    // The value is as it was each time.
    for _ in 0..2 {
        device.found = vec![there];
        assert_eq!((pair(&mut device), device.is_alone), (1, true));
        device.found = vec![there; 2];
        assert_eq!((pair(&mut device), device.is_alone), (0, false));
        let stores: Vec<_> = device
            .seen
            .drain(..)
            .filter(|seen| seen.2.is_some())
            .collect();
        assert_eq!(stores, [exchange(0), exchange(0), exchange(5)]);
    }
    device.is_alone = true;
    device.found = vec![there, there + 1];
    assert_eq!((pair(&mut device), device.is_alone), (1, false));
}

#[test]
fn an_atomic_on_a_device_is_not_known_and_does_nothing() {
    // ldadd x1, x3, [x2]; cas x1, x3, [x2]; stxr w3, x4, [x2]
    for word in [0xf821_0043, 0xc8a1_7c43, 0xc803_7c44] {
        let (vcpu, seen, done) = done(word, DEVICE);
        assert_eq!((done, seen.len()), (Err(Undone::Unknown), 0), "{word:08x}");
        assert_eq!((vcpu.cpu.x[1], vcpu.cpu.x[3]), (0x101, 0x303));
    }
}
