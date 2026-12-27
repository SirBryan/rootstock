//! EL1 asks the machine for what costs next to nothing to do, again and again from the same places: what is left is the way out
//! of the code and back into it.
use crate::cases::{Samples, now};
use crate::mmu::{Granule, climb};
use crate::psci;

const TIMES: u64 = 1000;
const PSCI_VERSION: u64 = 0x8400_0000;

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

/// The code goes on behind it.
fn read_register() {
    let interrupt = read!("s3_0_c12_c12_0"); // ICC_IAR1_EL1
    assert!(interrupt == 1023, "there is an interrupt");
}

/// Behind it other code begins, which has to be found.
fn call() {
    let version = psci::call(PSCI_VERSION, [0; 3]);
    assert!(version >> 16 == 1, "another firmware");
}

extern "C" fn main() {
    for (name, ask) in [
        ("a register that the machine answers", read_register as fn()),
        ("a call of the firmware", call),
    ] {
        let round = || {
            let since = now();
            (0..TIMES).for_each(|_| ask());
            now() - since
        };
        round();
        let mut samples = Samples::begin(name);
        while !samples.is_full() {
            samples.add(round(), TIMES);
        }
        samples.tell();
    }
}
