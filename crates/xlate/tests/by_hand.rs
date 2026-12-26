//! Loads and stores done by hand: what a device sees of them, and what one that fails leaves behind.

use runtime::{
    Access, AfterFault, CodePage, Exception, Fault, Frame, Host, Left, Next, PAGE_WORDS, SysReg,
    Translate, Undone,
};
use state::{Features, Plan, Vcpu};
use unit::SpaceId;
use xlate::Translator;

const DEVICE: u64 = 0x1000;

/// An access: the address, the bytes, and what is written.
type Seen = (u64, usize, Option<u64>);

/// A device of a page: it notes every access, and each byte reads as the low one of its address.
#[derive(Default)]
struct Device {
    seen: Vec<Seen>,
}

fn inside(va: u64, len: usize) -> Result<(), u64> {
    let mut bytes = va..va + len as u64;
    bytes
        .find(|va| va >> 12 != DEVICE >> 12)
        .map_or(Ok(()), Err)
}

impl Host for Device {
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
        let mut value = [0; 8];
        value[..from.len()].copy_from_slice(from);
        let value = u64::from_le_bytes(value);
        self.seen.push((va, from.len(), Some(value)));
        Ok(())
    }

    unsafe fn enter(&mut self, _: &mut Vcpu, _: &mut Frame) -> Left {
        unreachable!()
    }
    fn empty_returns(&self, _: bool) -> u64 {
        unreachable!()
    }
    fn space(&self, _: &Vcpu) -> SpaceId {
        unreachable!()
    }
    fn code_page(
        &mut self,
        _: &Vcpu,
        _: u64,
        _: &mut [u32; PAGE_WORDS],
    ) -> Result<CodePage, Fault> {
        unreachable!()
    }
    fn exception(&mut self, _: &mut Vcpu, _: Exception) -> Next {
        unreachable!()
    }
    fn data_fault(&mut self, _: &mut Vcpu, _: u64, _: bool) -> AfterFault {
        unreachable!()
    }
    fn sys_read(&mut self, _: &mut Vcpu, _: SysReg) -> Option<u64> {
        unreachable!()
    }
    fn sys_write(&mut self, _: &mut Vcpu, _: SysReg, _: u64) -> Option<Next> {
        unreachable!()
    }
    fn maintain(&mut self, _: &mut Vcpu, _: u32, _: u64) -> Next {
        unreachable!()
    }
    fn synchronize(&mut self, _: &mut Vcpu, _: u32) -> Next {
        unreachable!()
    }
    fn wait(&mut self, _: &mut Vcpu, _: u32) -> Next {
        unreachable!()
    }
    fn interrupted(&mut self, _: &mut Vcpu) -> Next {
        unreachable!()
    }
    fn call_others(&mut self) {
        unreachable!()
    }
}

/// Does `word` with X2 and SP at `at` and X`n` = 0x101 * `n` otherwise. Returns what the device saw.
fn done(word: u32, at: u64) -> (Vcpu, Vec<Seen>, Result<(), Undone>) {
    let (mut vcpu, mut device) = (Vcpu::RESET, Device::default());
    for (n, x) in (0..).zip(&mut vcpu.cpu.x) {
        *x = 0x101 * n;
    }
    (vcpu.cpu.x[2], vcpu.cpu.sp) = (at, at);
    vcpu.cpu.pc = DEVICE;
    let done =
        Translator::new(Plan::new(Features::default())).access(0, &mut vcpu, word, &mut device);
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
        (0xa8c1_07e0, &[read(0, 8), read(8, 8)]),
        (0x2900_0c41, &[write(0, 4, 0x101), write(4, 4, 0x303)]),
        // ldr q0, [x2]
        (0x3dc0_0040, &[read(0, 8), read(8, 8)]),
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
    // ldar w1, [x2]; ldxr w1, [x2]; ldtr w1, [x2]; add x0, x0, x0
    for (word, error) in [
        (0x88df_fc41, unaligned),
        (0x885f_7c41, Undone::Unknown),
        (0xb840_0841, Undone::Unknown),
        (0x8b00_0000, Undone::Unknown),
    ] {
        let (_, seen, done) = done(word, va);
        assert_eq!((done, seen.len()), (Err(error), 0), "{word:08x}");
    }
}
