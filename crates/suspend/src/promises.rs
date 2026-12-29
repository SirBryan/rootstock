//! What the guest was told about its machine. It looks once and never again, so the machine that goes on has to
//! be the same: in its numbers here, and in its CPU's registers as `el1` says, which shows the guest the old ones again.
use core::ops::Range;

use a64::SysReg;
use abi::Boot;
use el1::{Identity, SHOWN, identity};

use crate::Refusal;

const NUMBERS: [&str; 16] = [
    "the number of vCPUs",
    "the number of SPIs",
    "the RAM's address",
    "the RAM's size",
    "the address of the firmware's memory",
    "the size of the firmware's memory",
    "the address of the interrupt controller",
    "the address of its redistributors",
    "the counter's frequency",
    "the width of physical addresses",
    "the address of the AES engine",
    "the interrupt of the AES engine",
    "what DC ZVA zeroes",
    "the form of signed pointers",
    "the last vCPU in MPIDR_EL1",
    "the sizes of the caches",
];
/// The two of the AES engine. Older monitors wrote 0 for both, wherever it was. A machine that had none has 0 as well, and
/// its engine's own state then tells that from one with an engine.
const WERE_LEFT_OUT: Range<usize> = 10..12;
/// A signed pointer is the pointer itself, as nothing is signed. The guest's memory is full of them.
const UNSIGNED: u64 = 0;
pub const PROMISES: usize = NUMBERS.len() + SHOWN;

#[derive(Clone, Copy, Debug)]
pub struct Promises {
    numbers: [u64; NUMBERS.len()],
    identity: Identity,
}

impl Promises {
    /// Those of a machine that starts by `boot`, with so many SPIs of its.
    #[must_use]
    pub fn new(boot: &Boot, spis: usize, identity: &Identity) -> Promises {
        // It shows how they are numbered.
        let last = (boot.cpus as usize).saturating_sub(1);
        let number = identity.read(SysReg::MPIDR_EL1, last);
        // CCSIDR_EL1 of levels 1 and 2, which have 32 bits each.
        let [first, second] = [0, 2].map(|level| identity::cache(level).unwrap_or(0));
        let numbers: [u64; NUMBERS.len()] = [
            boot.cpus.into(),
            spis as u64,
            boot.ram.at,
            boot.ram.len,
            boot.firmware.at,
            boot.firmware.len,
            boot.gicd,
            boot.gicr,
            identity.counter_hz,
            identity.pa_bits.into(),
            boot.engine.at,
            boot.engine.spi.into(),
            identity::ZEROED,
            UNSIGNED,
            number.unwrap_or(0),
            first | second << 32,
        ];
        Promises {
            numbers,
            identity: *identity,
        }
    }

    /// A word for each.
    pub(crate) fn words(&self) -> impl Iterator<Item = u64> {
        self.numbers.into_iter().chain(self.identity.shown())
    }

    pub(crate) fn cpus(&self) -> usize {
        self.numbers[0] as usize
    }

    pub(crate) fn spis(&self) -> usize {
        self.numbers[1] as usize
    }

    /// Whether this machine keeps what these say. The numbers have to be the same, and of the CPU all that was told has to be here.
    pub(crate) fn hold(&self, words: &[u64]) -> Result<(), Refusal> {
        let (numbers, shown) = words.split_at(NUMBERS.len());
        for (at, (is, &was)) in self.numbers.into_iter().zip(numbers).enumerate() {
            let what = NUMBERS[at];
            if is != was && !(was == 0 && WERE_LEFT_OUT.contains(&at)) {
                return Err(Refusal::Promise { what, was, is });
            }
        }
        let shown = shown.as_array().ok_or(Refusal::NoState)?;
        self.identity.covers(shown).map_err(Refusal::Cpu)
    }
}
