//! Reads of a disk, by the driver of [`disk`]: how long one takes, and where its time goes. It needs QEMU's `virt` board, with its
//! PCI devices' configuration below 4 GiB. With a number in the upper half of `x0` it is a [`storm`] of so many rounds, and with [`bare::BESIDE_FLASH`]
//! in it single reads [beside a write to the flash memory](beside_flash). `cargo xtask disk` starts it, and the same reads on x86-64 beside it.
use core::arch::asm;
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

use disk::measure::{self, Times, Trouble};
use disk::pci::find;
use disk::virtio::{Ask, Disk, MEMORY, PAGE, SECTOR, SLOTS};
use disk::{Machine, storm};

use crate::cases::common::Line;
use crate::cases::now;
use crate::cpu::{Frame, hook};
use crate::gic::{self, CONFIGURE, ENABLE, GROUP};
use crate::mmu::{ACCESSED, DEVICE, Granule, HIGH, PXN, Tables, UXN, VALID, climb, fresh, reach};
use crate::programs::EFFORT;
use crate::psci;
use crate::serial::Serial;

/// Where `virt` has the configuration of its PCI devices with `highmem-ecam=off`, free addresses for their registers, and the
/// frame that makes an SPI of a message.
const CONFIGURATION: u64 = 0x3f00_0000;
const WINDOW: u64 = 0x1000_0000;
const FRAME: u64 = 0x0802_0000;
/// In the frame: which SPIs it has, and where a message goes.
const TYPE: u64 = 8;
const MESSAGE: u64 = 0x40;
/// The second of `virt`'s flash memories, and its command that has the next write stored: for each of the two chips that a word is on.
const FLASH: u64 = 0x0400_0000;
const STORE: u32 = 0x0040_0040;

/// How many interrupts were taken.
static CAME: AtomicU32 = AtomicU32::new(0);

/// For the other vCPU, when it is to write to the flash memory, and its answer: when that write was over.
static WRITE: Line = Line::new();
static WRITTEN: Line = Line::new();

struct Board {
    interrupt: u64,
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
    fn hertz(&self) -> u64 {
        read!("cntfrq_el0")
    }
    fn interrupts(&self) -> u32 {
        CAME.load(SeqCst)
    }
    fn sleep(&self, known: u32) {
        // Masked, an interrupt ends the `wfi` all the same, and none comes between the look and it.
        mask();
        while CAME.load(SeqCst) == known {
            // SAFETY: waits for an interrupt.
            unsafe { asm!("wfi", options(nomem, nostack)) };
            unmask();
            mask();
        }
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

/// While it isn't 0, [`Disk::counts`]: the handler then does what a driver's does, and leaves in [`HANDLED`] how many are done.
static DONE: Line = Line::new();
static TELL: Line = Line::new();
static HANDLED: Line = Line::new();

/// Takes the interrupt, which is the only one.
fn take(_: &mut Frame) {
    let interrupt = gic::acknowledge();
    if DONE.get() != 0 {
        let (done, tell) = (DONE.get() as *const u16, TELL.get() as *mut u16);
        // SAFETY: a place of the queue, which the disk writes.
        let read = || unsafe { done.read_volatile() };
        let mut seen = read();
        loop {
            // SAFETY: a place of the queue, which the disk only reads. The next one is to have an interrupt again.
            unsafe { tell.write_volatile(seen) };
            // SAFETY: only waits.
            unsafe { asm!("dsb sy", options(nostack)) };
            if read() == seen {
                break;
            }
            seen = read();
        }
        HANDLED.set(seen.into());
        // What is done from here on comes while the interrupt is active, for up to 3 us.
        let until = now() + u64::from(CAME.load(SeqCst)) * 7 % 64;
        while now() < until {}
    }
    gic::end(interrupt);
    CAME.fetch_add(1, SeqCst);
}

/// Sixteen reads at once, again and again, where nobody but the interrupt's handler looks at what is done. So an interrupt that comes
/// while the one before is still active has to be taken as well, or the rest is never heard of.
fn by_the_handler(disk: &mut Disk<'_, Board>, rounds: u64) -> Result<(), Trouble> {
    let machine = disk.machine;
    let [done, tell] = disk.counts();
    HANDLED.set(disk.done().into());
    disk.tell_at(disk.done().wrapping_add(1));
    TELL.set(tell as u64);
    DONE.set(done as u64);
    let first = machine.interrupts();
    for round in 0..rounds {
        let before = disk.asked();
        for slot in 0..SLOTS {
            let sector = (round * 7 + slot) % (disk.sectors * SECTOR / PAGE) * PAGE / SECTOR;
            let read = Ask::Read { sector, len: 4096 };
            disk.ask(slot, if slot % 4 == 3 { Ask::Name } else { read });
        }
        if disk.show(before) {
            disk.ring();
        }
        let since = now();
        while HANDLED.get() != u64::from(disk.asked()) {
            if now() - since > machine.hertz() {
                let all = disk.done() == disk.asked();
                return Err(if all { Trouble::Lost } else { Trouble::Late });
            }
        }
    }
    DONE.set(0);
    let came = machine.interrupts().wrapping_sub(first);
    say!(
        "seen by the handler alone: {} reads, {came} interrupts",
        rounds * SLOTS
    );
    Ok(())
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
    for at in [FLASH, WINDOW, CONFIGURATION / block * block] {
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
    let board = Board { interrupt };
    let memory = fresh(MEMORY.div_ceil(1 << 14));
    let Some(mut disk) = find(&board).and_then(|places| Disk::new(&board, places, memory)) else {
        say!("there is no disk that can do what macOS's does");
        return;
    };
    say!(
        "{} MiB, {} ticks a second",
        disk.sectors >> 11,
        board.hertz()
    );
    let answer = match EFFORT.load(SeqCst) {
        1 => {
            // SAFETY: memory of its own that nobody else has, of zeros and large enough.
            let times = unsafe { &mut *reach::<Times>(fresh(2)) };
            measure::all(&mut disk, times, &mut Serial)
        }
        rounds if rounds & bare::BESIDE_FLASH != 0 => {
            beside_flash(&mut disk, rounds & !bare::BESIDE_FLASH)
        }
        rounds => by_the_handler(&mut disk, rounds)
            .and_then(|()| storm::all(&mut disk, rounds, &mut Serial)),
    };
    if let Err(trouble) = answer {
        say!("{trouble}");
    }
}

/// Whether QEMU can sleep through a read's end while its thread of another vCPU waits for a file itself: single reads, each beside one
/// write to the flash memory. Of four, one write begins from 60 us before the read to 60 us behind it, and three so that the read is
/// over in the write's last microseconds, by how long both took so far. The other vCPU then does nothing more, as its next write would have
/// QEMU see to the read.
fn beside_flash(disk: &mut Disk<'_, Board>, rounds: u64) -> Result<(), Trouble> {
    /// Reads that may be slept through until this gives up, as each takes a second.
    const MOST: u64 = 8;
    let machine = disk.machine;
    let us = |ticks: u64| ticks * 1_000_000 / machine.hertz();
    psci::start(1);
    let reach = machine.hertz() * 60 / 1_000_000;
    let (mut slept, mut close, mut longest) = (0, 0, 0);
    // How long each takes, in 64ths.
    let (mut a_read, mut a_write) = (0, 0);
    for round in 0..rounds {
        let (before, known) = (disk.asked(), machine.interrupts());
        let sector = round % (disk.sectors * SECTOR / PAGE) * PAGE / SECTOR;
        disk.ask(0, Ask::Read { sector, len: 4096 });
        disk.tell_at(disk.asked());
        let read = now() + 2 * reach;
        let write = if round % 4 == 0 {
            read - reach + round / 4 % (2 * reach)
        } else {
            (read + a_read / 64 + round % (reach / 6)).max(now() + a_write / 64) - a_write / 64
        };
        WRITTEN.set(0);
        WRITE.set(write);
        while now() < read {}
        if disk.show(before) {
            disk.ring();
        }
        let wait = |hertz: u64| {
            while machine.interrupts() == known && now() < read + hertz {}
            machine.interrupts() != known
        };
        let came = wait(machine.hertz());
        let took = now() - read;
        while WRITTEN.get() == 0 {}
        a_write += (WRITTEN.get() - write).min(reach * 4) - a_write / 64;
        a_read += took.min(reach * 4) - a_read / 64;
        close += u64::from(WRITTEN.get().wrapping_sub(read + took) <= reach / 6);
        if came {
            longest = longest.max(took);
            continue;
        }
        slept += 1;
        say!(
            "slept through one whose write began {} ticks before it, and took {}",
            read.wrapping_sub(write).cast_signed(),
            WRITTEN.get() - write
        );
        WRITTEN.set(0);
        WRITE.set(now());
        if !wait(3 * machine.hertz()) {
            return Err(if disk.done() == before {
                Trouble::Late
            } else {
                Trouble::Lost
            });
        }
        if slept == MOST {
            break;
        }
    }
    say!(
        "beside a write to the flash memory: {rounds} reads, {close} over in the last 10 us of their write, {slept} slept through; the longest other took {} us, a write {} us",
        us(longest),
        us(a_write / 64)
    );
    if slept != 0 {
        return Err(Trouble::Late);
    }
    say!("all was read");
    Ok(())
}

/// Writes to the flash memory when it is told to.
pub(crate) fn other() -> ! {
    let mut last = 0;
    loop {
        gic::put(FLASH, STORE);
        let at = loop {
            let at = WRITE.get();
            if at != last {
                break at;
            }
        };
        last = at;
        while now() < at {}
        gic::put(FLASH, 0);
        WRITTEN.set(now());
    }
}
