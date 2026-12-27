//! What the monitor and the VMM (QEMU, or `run-vm`) share. `include/monitor_abi.h` says the same in C; both files check every offset, and the
//! test below holds their numbers together.
//!
//! **Guest-physical memory** is laid out by the VMM:
//!
//! | From | To | What |
//! |---|---|---|
//! | 0 | [`LOW_END`] | The monitor's own memory: first page tables, [`Boot`], [`Shared`], image, heap, code cache |
//! | 0xfec00000 | 4 GiB | Nothing: the x86 interrupt controllers' addresses |
//! | 4 GiB | `Boot::low_base` | ARM physical addresses 4 GiB and up, at the same numbers |
//! | `Boot::low_base` | + 4 GiB | ARM physical addresses 0 to 4 GiB: firmware and devices |
//! | behind that | | `Boot::store`: the translation file as it is now, read-only |
//!
//! [`Boot::guest_physical`] is that rule. It never changes while the machine runs, and holds for addresses with nothing behind them. What is
//! behind an address (memory, a device, nothing) is the VMM's to change, and the monitor does not ask: an access to a device leaves the virtual
//! machine by itself, and is a plain one of 1, 2, 4 or 8 bytes with `mov`, the only form every VMM can be relied on to understand.
//!
//! **Start.** Every vCPU starts at once, in 64-bit mode at ring 0, interrupts off, at the image's first byte, with `rdi` = the guest-physical address
//! of `Boot`, `rsi` = its number from 0, and no stack. Its page tables map guest-physical 0 to 4 GiB at the same addresses, writable and
//! executable. CR4 has PAE, OSFXSR and OSXMMEXCPT, EFER has LME, LMA and NXE; all else is the monitor's to turn on. The local
//! APIC has the vCPU's number as its id, in xAPIC mode, as after an x86 reset; the monitor turns x2APIC on itself. There is no other x86
//! interrupt controller. After a machine reset the image, `Boot` and `Shared` are as at the first
//! start, and the heap and the cache hold whatever they held. All that was asked for of the file is done before the reset.
#![no_std]
use core::mem::offset_of;
use core::sync::atomic::{AtomicU32, AtomicU64};

/// "monitor\0"
pub const MAGIC: u64 = u64::from_le_bytes(*b"monitor\0");
/// Counted up by any change of this file that the other side can notice.
pub const VERSION: u32 = 6;
/// The monitor's own memory ends here at the latest.
pub const LOW_END: u64 = 0xfec0_0000;

/// vCPUs at most.
pub const MAX_CPUS: u32 = 64;
/// The state of a machine has no more bytes than this, whatever machine it is.
pub const STATE_LEN: u64 = 256 << 10;

/// The image's first 32 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageHeader {
    /// A jump over this header: the entry is the image's first byte.
    pub jump: [u8; 8],
    pub magic: u64,
    pub version: u32,
    pub reserved: u32,
    /// Bytes of memory the image takes, its zeroed data included: a multiple of 4096.
    pub memory: u64,
}

/// A range of guest-physical memory.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub at: u64,
    pub len: u64,
}

/// An engine for AES that a machine for macOS has beside its CPUs, and that the monitor answers for itself. It clears all of this once it has
/// read it, as the keys are to be nowhere that a report of a crash could have.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Engine {
    /// Where its registers are, in ARM physical addresses. 0: the machine has none.
    pub at: u64,
    /// Which SPI it raises, from 0: 18 is interrupt 50.
    pub spi: u32,
    /// How many of `key` there are: the keys that the machine has itself, and which ARM code can use but not read.
    pub keys: u32,
    pub key: [EngineKey; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct EngineKey {
    /// The number by which ARM code asks for it.
    pub name: u32,
    /// Its length: 128, 192 or 256.
    pub bits: u32,
    pub key: [u8; 32],
}

/// Without the key, so that no log has it.
impl core::fmt::Debug for EngineKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "key {} of {} bits", self.name, self.bits)
    }
}

/// Written by the VMM before the start, only read after it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Boot {
    pub magic: u64,
    pub version: u32,
    /// How many vCPUs run; each has a number below this.
    pub cpus: u32,
    /// The image as loaded with its zeroed data: `ImageHeader::memory` bytes.
    pub image: Span,
    /// The monitor's to use: page tables, stacks, tables.
    pub heap: Span,
    /// Translated code, within 2 GiB of the image.
    pub cache: Span,
    /// [`Shared`].
    pub shared: Span,
    /// The guest's memory, in ARM physical addresses.
    pub ram: Span,
    /// Where ARM physical address 0 is.
    pub low_base: u64,
    /// The first ARM instruction, a physical address, and x0 there.
    pub arm_entry: u64,
    pub arm_x0: u64,
    /// What `CNTFRQ_EL0` reads, and the time-stamp counter's rate.
    pub counter_hz: u64,
    pub tsc_hz: u64,
    /// The width of ARM physical addresses the machine uses.
    pub pa_bits: u32,
    /// SPIs, from interrupt 32 on.
    pub spis: u32,
    /// The GIC's distributor, its redistributors (0x20000 for each vCPU) in ARM physical addresses. The monitor answers there itself.
    pub gicd: u64,
    pub gicr: u64,
    /// The translation file, read-only and as it is at each moment: what a [`Do::Write`] has put there can be read here once that is done.
    /// Its length never changes while the machine runs, and is a multiple of 4096. Where nothing was written, or what was is given
    /// back, it reads as zeros. `at` is 0 where the VMM keeps no file: then no [`Item`] is done.
    ///
    /// All of it turns to zeros, at any moment, if the disk fails to give a page. So what is checked and what is then used must be one copy.
    pub store: Span,
    /// More of the guest's memory, for its firmware: in ARM physical addresses below 4 GiB, apart from `ram`, and whole pages of any
    /// size that ARM has, so both numbers are multiples of 64 KiB.
    /// Its length is 0 where there is none.
    pub firmware: Span,
    pub engine: Engine,
    /// The machine doesn't start at `arm_entry`: it goes on from this, which another monitor has shown at [`Shared::state_at`]. Whole pages of the
    /// monitor's own memory, apart from the other spans, that only the monitor uses; what is behind the state in them doesn't matter.
    /// Its length is 0 where the machine starts, and so after every reset.
    ///
    /// Before the first vCPU runs, the VMM has put back all memory, all devices, and `level` and `raised` as they were behind the
    /// devices. It has also marked the state as used, on the disk: a second machine from one state would write over the disk of the first.
    pub state: Span,
}

impl Boot {
    /// Where the VM has an ARM physical address.
    pub const fn guest_physical(&self, arm: u64) -> u64 {
        if arm < 1 << 32 {
            self.low_base + arm
        } else {
            arm
        }
    }

    /// The ARM physical address of what the VM has at `at`, if it has one.
    pub const fn arm_physical(&self, at: u64) -> u64 {
        let low = at.wrapping_sub(self.low_base);
        if low < 1 << 32 { low } else { at }
    }
}

/// Written by both while the machine runs. All zero at the start.
#[repr(C)]
#[derive(Debug, Default)]
pub struct Shared {
    /// The level of each SPI, bit 0 of the first word being interrupt 32. Written by the VMM.
    pub level: [AtomicU64; 16],
    /// An SPI's line has gone up. Set by the VMM after `level`, cleared by the monitor with an exchange. The monitor takes both over once before the
    /// first ARM instruction, with its interrupts on already. So what stands here then needs no interrupt.
    pub raised: [AtomicU64; 16],
    /// The vCPU that gets the VMM's interrupts, [`VECTOR`] on its local APIC. Written by the monitor; the VMM reads it for each one.
    pub irq_cpu: AtomicU32,
    /// Not 0: every vCPU is to stop between two ARM instructions, write its [`Registers`] with this number in `parked`, and make the call
    /// [`Call::Parked`]. The VMM sets it, sends each vCPU [`VECTOR`], and makes it 0 once it has seen enough, or doesn't want to wait
    /// any longer: some may not have called by then. Each time it is one more than the last time, and it comes round to 1.
    /// Not before `registers_at` is there. All are parked once each has called with this number.
    ///
    /// That holds for vCPUs that sleep or are switched off as well. One that waits for another, for its answer to a `dsb`, still gets it:
    /// whoever parks has let go of all that others may wait for.
    pub park: AtomicU32,
    /// The vCPUs' [`Registers`], one after the other, and the size of each, which may grow. Written by the monitor before its first
    /// `Ready`.
    pub registers_at: AtomicU64,
    pub registers_size: AtomicU64,
    /// Where a list of [`Item`]s is, whole and inside `Boot::heap` or `Boot::cache`: what is to be done with the translation file. Written
    /// by the monitor before [`Call::Save`], as is `save_len`. Neither they nor the list nor the bytes it names change until `saved` has
    /// gone up.
    pub save_at: AtomicU64,
    /// How many items it has: 1 to [`ITEMS`].
    pub save_len: AtomicU64,
    /// How many lists the VMM is through with since this start or reset. What came of each item is in [`Item::done`], written before.
    pub saved: AtomicU64,
    /// Memory that a device has and that is plain memory of the VM too, such as a screen's: where it begins in ARM-physical addresses, and
    /// its length. It lies below 4 GiB, apart from `ram` and `firmware`, and both numbers are multiples of 64 KiB. A length of 0: no such
    /// one. The monitor lets ARM code reach it as it does the RAM, whatever kind of memory ARM's own tables say it is. What is
    /// not here works too, by an exit for each access or by hand.
    ///
    /// The VMM writes here while no vCPU runs, adds 1 to `plain_changes`, and sends every vCPU [`VECTOR`] before one runs on.
    pub plain: [[AtomicU64; 2]; 8],
    /// How often `plain` has changed. Each vCPU takes its interrupt before it goes on with ARM code, and gives up all it has mapped.
    pub plain_changes: AtomicU64,
    /// Bytes ever written to the log; the next goes to this modulo its length. The VMM prints what is new at [`Call::Log`].
    pub log_end: AtomicU64,
    pub log: Log,
    /// Where the machine's state is, once all vCPUs are parked with one number and until `park` is 0 again: all of it that is not in memory or in
    /// devices, for a machine that is suspended. The form is the monitor's own, and [`Boot::state`] takes it. Written before the first `Ready`,
    /// as is its length of at most [`STATE_LEN`].
    ///
    /// Lines may still change while it is taken, as the devices come to rest. Those changes are in `level` and `raised`, which the VMM saves behind them.
    pub state_at: AtomicU64,
    pub state_len: AtomicU64,
}

/// Something to do with the translation file. The VMM reads a list once, as [`Call::Save`] comes, and does its items one after the other.
///
/// An item outside of the file, or a write from outside of `Boot::heap` and `Boot::cache`, is not done, and the VMM's log says so. A list
/// that lies elsewhere or is too long ends the machine: the monitor's own state is wrong then.
#[repr(C)]
#[derive(Debug, Default)]
pub struct Item {
    /// A [`Do`].
    pub what: u32,
    /// Written by the VMM, and good once `saved` has gone up: 1, it is done. 2: it is not, as the disk is full or fails, or for want of a
    /// file. Then those bytes of the file may be anything.
    pub done: AtomicU32,
    /// For [`Do::Write`]: where the bytes are, a guest-physical address.
    pub at: u64,
    /// Which bytes of the file, from its first on. This and the length are multiples of 4096, and the length is at most 512 MiB, but for
    /// [`Do::GiveBack`].
    pub to: u64,
    pub len: u64,
}

/// A list has this many items at most.
pub const ITEMS: u64 = 64;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do {
    /// Writes the bytes to the file. What comes to the disk first nobody says, if the host stops.
    Write = 1,
    /// Those bytes of the file are needed no more: the disk has the room again, and they read as zeros.
    GiveBack = 2,
    /// The monitor will read these soon. Done at once, whether they are in memory by then or not.
    ReadAhead = 3,
}

pub const LOG_LEN: usize = 16384 - 464;
#[repr(transparent)]
pub struct Log(pub [core::cell::UnsafeCell<u8>; LOG_LEN]);
/// SAFETY: one writer at a time, under the monitor's own lock; the VMM is outside of Rust's view.
unsafe impl Sync for Log {}
impl Default for Log {
    fn default() -> Log {
        Log([const { core::cell::UnsafeCell::new(0) }; LOG_LEN])
    }
}
impl core::fmt::Debug for Log {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.write_str("Log")
    }
}

/// What the ARM architecture says a vCPU's state is, for the VMM's debugger. The monitor keeps its state in a form of its own and
/// fills this in for [`Shared::park`]. What the VMM writes here has no effect.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Registers {
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub sp_el1: u64,
    /// The next instruction.
    pub pc: u64,
    /// The level, the flags, the masks and the rest, each bit where SPSR_EL1 has it. Flags that no code reads any more may be older ones.
    pub pstate: u64,
    pub fpcr: u32,
    pub fpsr: u32,
    /// Each register's low half first.
    pub v: [[u64; 2]; 32],
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
    /// This and all that follow are EL1's.
    pub tpidr_el1: u64,
    pub sctlr: u64,
    pub tcr: u64,
    pub ttbr0: u64,
    pub ttbr1: u64,
    pub mair: u64,
    pub cpacr: u64,
    pub vbar: u64,
    pub esr: u64,
    pub far: u64,
    pub elr: u64,
    pub spsr: u64,
    pub par: u64,
    pub contextidr: u64,
    /// 1: PSCI has the vCPU switched on. If not, nothing else here means anything.
    pub on: u32,
    /// The [`Shared::park`] that this was written for. The call with another one is of a vCPU that is late, and which calls again.
    pub parked: u32,
}

/// The interrupt vector of a changed SPI line or `park`.
pub const VECTOR: u8 = 0xe0;
/// What the monitor writes to with `out dx, eax` to call the VMM: a [`Call`].
pub const PORT: u16 = 0x5e00;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// The guest has switched itself off. The machine stops a moment later, so the vCPU may come back from the call: it then waits.
    Off = 1,
    /// The guest asks for a reset. The vCPU may come back from this call too.
    Reset = 2,
    /// The monitor has given up. The log says why. It does not return.
    Crash = 3,
    /// The log has something new.
    Log = 4,
    /// This vCPU has stopped for `park`, and its [`Registers`] are written. Returns once `park` is another number than the one there.
    Parked = 5,
    /// The monitor has set itself up, from the first vCPU, before the first ARM instruction.
    Ready = 6,
    /// The [`Item`]s at `Shared::save_at` are to be done. Returns at once; one list at a time.
    Save = 7,
    /// The machine can't go on from [`Boot::state`], and the log says why. Nothing of the ARM system's memory has changed. It does not return.
    NoState = 8,
}

const _: () = {
    assert!(
        size_of::<Boot>() == 384 && size_of::<Shared>() == 16384 && size_of::<ImageHeader>() == 32
    );
    assert!(
        offset_of!(Boot, image) == 16
            && offset_of!(Boot, heap) == 32
            && offset_of!(Boot, cache) == 48
    );
    assert!(
        offset_of!(Boot, shared) == 64
            && offset_of!(Boot, ram) == 80
            && offset_of!(Boot, low_base) == 96
    );
    assert!(
        offset_of!(Boot, arm_entry) == 104
            && offset_of!(Boot, arm_x0) == 112
            && offset_of!(Boot, counter_hz) == 120
    );
    assert!(
        offset_of!(Boot, tsc_hz) == 128
            && offset_of!(Boot, pa_bits) == 136
            && offset_of!(Boot, spis) == 140
    );
    assert!(offset_of!(Boot, gicd) == 144 && offset_of!(Boot, gicr) == 152);
    assert!(offset_of!(Boot, store) == 160 && offset_of!(Boot, firmware) == 176);
    assert!(offset_of!(Boot, engine) == 192 && offset_of!(Engine, key) == 16);
    assert!(offset_of!(Boot, state) == 368);
    assert!(size_of::<EngineKey>() == 40 && offset_of!(EngineKey, key) == 8);
    assert!(
        offset_of!(Shared, raised) == 128
            && offset_of!(Shared, irq_cpu) == 256
            && offset_of!(Shared, park) == 260
    );
    assert!(
        offset_of!(Shared, registers_at) == 264
            && offset_of!(Shared, registers_size) == 272
            && offset_of!(Shared, save_at) == 280
    );
    assert!(
        offset_of!(Shared, save_len) == 288
            && offset_of!(Shared, saved) == 296
            && offset_of!(Shared, plain) == 304
    );
    assert!(
        offset_of!(Shared, plain_changes) == 432
            && offset_of!(Shared, log_end) == 440
            && offset_of!(Shared, log) == 448
    );
    assert!(offset_of!(Shared, state_at) == 16368 && offset_of!(Shared, state_len) == 16376);
    assert!(
        size_of::<Registers>() == 936
            && offset_of!(Registers, sp_el0) == 248
            && offset_of!(Registers, fpcr) == 280
            && offset_of!(Registers, v) == 288
    );
    assert!(size_of::<Item>() == 32 && offset_of!(Item, done) == 4 && offset_of!(Item, at) == 8);
    assert!(offset_of!(Item, to) == 16 && offset_of!(Item, len) == 24);
    assert!(offset_of!(Registers, sctlr) == 824 && offset_of!(Registers, on) == 928);
    assert!(offset_of!(Registers, parked) == 932);
};
