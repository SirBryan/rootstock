//! Reads of a disk, by the driver of [`disk`]: how long one takes, and where its time goes. It needs QEMU's `virt` board, with its
//! PCI devices' configuration below 4 GiB. `cargo xtask disk` starts it, and the same reads on x86-64 beside it.
use core::arch::asm;
use core::cell::Cell;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

use disk::Machine;
use disk::measure::{Times, all};
use disk::pci::find;
use disk::virtio::{Disk, MEMORY};

use crate::cases::now;
use crate::cpu::{Frame, hook};
use crate::gic::{self, CONFIGURE, ENABLE, GROUP};
use crate::mmu::{ACCESSED, DEVICE, Granule, HIGH, PXN, Tables, UXN, VALID, climb, fresh, reach};

/// Where `virt` has the configuration of its PCI devices with `highmem-ecam=off`, free addresses for their registers, and the
/// frame that makes an SPI of a message.
const CONFIGURATION: u64 = 0x3f00_0000;
const WINDOW: u64 = 0x1000_0000;
const FRAME: u64 = 0x0802_0000;
/// In the frame: which SPIs it has, and where a message goes.
const TYPE: u64 = 8;
const MESSAGE: u64 = 0x40;

/// How many interrupts were taken.
static CAME: AtomicU32 = AtomicU32::new(0);

struct Board {
    interrupt: u64,
    /// How many of them [`Board::interrupted`] and [`Board::sleep`] have told of.
    seen: Cell<u32>,
}

impl Machine for Board {
    fn config(&self, device: u32, register: u32) -> u32 {
        gic::get(CONFIGURATION + u64::from(device << 15 | register))
    }
    fn configure(&self, device: u32, register: u32, value: u32) {
        gic::put(CONFIGURATION + u64::from(device << 15 | register), value);
    }
    fn reach(&self, physical: u64) -> *mut u8 {
        reach(physical)
    }
    fn window(&self) -> u64 {
        WINDOW
    }
    fn message(&self) -> (u64, u32) {
        (FRAME + MESSAGE, self.interrupt as u32)
    }
    fn now(&self) -> u64 {
        now()
    }
    fn barrier(&self) {
        // SAFETY: only waits.
        unsafe { asm!("dsb sy", options(nostack)) };
    }
    fn interrupted(&self) -> bool {
        let came = CAME.load(SeqCst);
        self.seen.replace(came) != came
    }
    fn sleep(&self) {
        // Masked, an interrupt ends the `wfi` all the same, and none comes between the look and it.
        mask();
        while CAME.load(SeqCst) == self.seen.get() {
            // SAFETY: waits for an interrupt.
            unsafe { asm!("wfi", options(nomem, nostack)) };
            unmask();
            mask();
        }
        self.seen.set(CAME.load(SeqCst));
        unmask();
    }
}

fn mask() {
    // SAFETY: only keeps interrupts out.
    unsafe { asm!("msr daifset, #2", options(nostack)) };
}

fn unmask() {
    // SAFETY: the handler keeps all registers.
    unsafe { asm!("msr daifclr, #2", "isb", options(nostack)) };
}

/// Takes the interrupt, which is the only one.
fn take(_: &mut Frame) {
    gic::end(gic::acknowledge());
    CAME.fetch_add(1, SeqCst);
}

pub(crate) fn run() -> ! {
    climb(Granule::K16, main)
}

extern "C" fn main() {
    let tables = Tables {
        granule: Granule::K16,
        root: read!("ttbr1_el1") & 0xffff_ffff_c000,
    };
    let block = Granule::K16.entry(2);
    for at in [WINDOW, CONFIGURATION / block * block] {
        tables.map(HIGH + at, 2, at, VALID | DEVICE | ACCESSED | PXN | UXN);
    }
    gic::start();
    gic::join();
    let interrupt = u64::from(gic::get(FRAME + TYPE) >> 16 & 0x3ff);
    gic::mark(GROUP, interrupt);
    gic::set_priority(interrupt, 0xa0);
    gic::route(interrupt, 0);
    // By edges, as a message has no level.
    gic::put(
        bare::GICD + CONFIGURE + interrupt / 16 * 4,
        2 << (interrupt % 16 * 2),
    );
    gic::mark(ENABLE, interrupt);
    hook(Some(take));
    unmask();
    let board = Board {
        interrupt,
        seen: Cell::new(0),
    };
    let memory = fresh(MEMORY.div_ceil(1 << 14));
    let Some(mut disk) = find(&board).and_then(|places| Disk::new(&board, places, memory)) else {
        say!("there is no disk that can do what macOS's does");
        return;
    };
    say!(
        "{} MiB, {} ticks a second",
        disk.sectors >> 11,
        read!("cntfrq_el0")
    );
    // SAFETY: memory of its own that nobody else has, of zeros and large enough.
    let times = unsafe { &mut *reach::<Times>(fresh(2)) };
    if let Err(trouble) = all(&mut disk, times, &mut crate::serial::Serial) {
        say!("{trouble}");
    }
}
