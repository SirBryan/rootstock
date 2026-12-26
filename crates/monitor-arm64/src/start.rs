//! From the first instruction to Rust.
//!
//! The monitor has one slot of 512 GiB of addresses in the high half, among those that the guest's own are not
//! in: a guest address has 47 bits in each half and the CPU's 48. In the slot is all the machine's memory at
//! [`HERE`] plus its physical address, and the monitor's own file in the last GiB. Every table for the high
//! half has the slot; nothing at EL0 has a right to it.
use core::arch::global_asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use monitor_arm64::{Boot, IMAGE_ALIGN, MAGIC};

use crate::{heap, vcpu};

/// Where physical address 0 is.
pub(crate) const HERE: u64 = 0xffff_2000_0000_0000;
/// The slot's place in the top table of the high half.
pub(crate) const SLOT: usize = (HERE >> 39) as usize & 511;
/// `link.ld` has it too.
const IMAGE: u64 = HERE + (511 << 30);

pub(crate) const CPUS: usize = 8;
const STACK: usize = 0x1_0000;

#[repr(C, align(0x10000))]
struct Stacks(UnsafeCell<[[u8; STACK]; CPUS]>);
// SAFETY: each vCPU uses its own.
unsafe impl Sync for Stacks {}
static STACKS: Stacks = Stacks(UnsafeCell::new([[0; STACK]; CPUS]));

/// The slot's tables, the low half that the first instructions run on, and one that is always empty.
#[repr(C, align(4096))]
struct Tables(UnsafeCell<[[u64; 512]; 5]>);
// SAFETY: written before there is a second vCPU, and by nobody after that.
unsafe impl Sync for Tables {}
static TABLES: Tables = Tables(UnsafeCell::new([[0; 512]; 5]));

/// The physical address of the file.
static LOADED: AtomicU64 = AtomicU64::new(0);

/// The physical address of something of the monitor's own file.
pub(crate) fn physical<T>(of: *const T) -> u64 {
    of.addr() as u64 - IMAGE + LOADED.load(Relaxed)
}

/// Where the machine has physical address `at`.
pub(crate) fn at(at: u64) -> *mut u8 {
    (HERE + at) as *mut u8
}

/// The descriptor of the slot, for a top table of the high half.
pub(crate) fn slot() -> u64 {
    (physical(TABLES.0.get()) + 4096) | 3
}

/// The physical address of a table without an entry.
pub(crate) fn nothing() -> u64 {
    physical(TABLES.0.get()) + 4 * 4096
}

pub(crate) fn boot() -> &'static Boot {
    let page = at(LOADED.load(Relaxed) - IMAGE_ALIGN).cast::<Boot>();
    // SAFETY: whoever started the monitor put it there, nobody writes it, and any bytes are one.
    unsafe { &*page }
}

/// This vCPU's number, from 0: whose stack it is on.
pub(crate) fn number() -> usize {
    let sp: usize;
    // SAFETY: only reads a register.
    unsafe {
        core::arch::asm!("mov {}, sp", out(reg) sp, options(nomem, nostack, preserves_flags))
    };
    (sp - 1 - STACKS.0.get().addr()) / STACK
}

/// MAIR_EL1: normal memory, then a device's.
const MAIR: u64 = 0x04ff;
/// TCR_EL1: 48 bits in both halves, tables of 4 KiB in the caches of all, addresses of 40 bits, and the
/// address space's number, of 16 bits, in TTBR0. The bits TBI0 and TBI1 are the guest's.
pub(crate) const TCR: u64 = 16
    | 1 << 8
    | 1 << 10
    | 3 << 12
    | 16 << 16
    | 1 << 24
    | 1 << 26
    | 3 << 28
    | 2 << 30
    | 2 << 32
    | 1 << 36;
/// SCTLR_EL1: the MMU and the caches on, the monitor's stack pointer checked, and the bits that ARMv8.0 has as
/// one. All instructions of EL0 that a kernel can keep from its programs trap; [`crate::way::Allowed`] has
/// those that the guest may do.
pub(crate) const SCTLR: u64 =
    1 | 1 << 2 | 1 << 3 | 1 << 11 | 1 << 12 | 1 << 20 | 1 << 22 | 1 << 23 | 1 << 28 | 1 << 29;

global_asm!(
    ".section .text.start, \"ax\"",
    ".global _start",
    "_start:",
    "msr daifset, #15",
    "adr x19, _start",
    // The tables, as physical memory: the MMU is off.
    "adrp x20, {tables}",
    "add x20, x20, :lo12:{tables}",
    "add x21, x20, #4096",
    "add x22, x21, #4096",
    // The top of the high half, with the slot.
    "orr x1, x21, #3",
    "str x1, [x20, #{slot}]",
    // The slot: a GiB of devices, then memory, up to what this machine can have.
    "ldr x1, =0x0060000000000405",
    "str x1, [x21]",
    "ldr x1, =0x0060000040000701",
    "mov x3, #0x40000000",
    "mov x2, #1",
    "1: str x1, [x21, x2, lsl #3]",
    "add x1, x1, x3",
    "add x2, x2, #1",
    "cmp x2, #17",
    "b.lo 1b",
    // Its last GiB: the file, in blocks of 2 MiB.
    "orr x1, x22, #3",
    "str x1, [x21, #4088]",
    "ldr x1, =0x0040000000000701",
    "orr x1, x1, x19",
    "mov x2, #0",
    "2: str x1, [x22, x2, lsl #3]",
    "add x1, x1, #0x200000",
    "add x2, x2, #1",
    "cmp x2, #8",
    "b.lo 2b",
    // The low half as it is now: only until the jump up.
    "add x23, x22, #4096",
    "ldr x1, =0x0040000040000701",
    "mov x2, #1",
    "3: str x1, [x23, x2, lsl #3]",
    "add x1, x1, x3",
    "add x2, x2, #1",
    "cmp x2, #17",
    "b.lo 3b",
    // Whatever the caches have of this is older.
    "mov x2, x20",
    "add x3, x20, #20480",
    "4: dc ivac, x2",
    "add x2, x2, #16",
    "cmp x2, x3",
    "b.lo 4b",
    "dsb sy",
    "mov x24, #0",
    "mov x25, x19",
    "adrp x26, {first}",
    "add x26, x26, :lo12:{first}",
    "b 6f",
    // Another vCPU, by PSCI: x0 is its number.
    ".global other_start",
    "other_start:",
    "msr daifset, #15",
    "adr x19, _start",
    "adrp x20, {tables}",
    "add x20, x20, :lo12:{tables}",
    "add x23, x20, #12288",
    "mov x24, x0",
    "adrp x26, {other}",
    "add x26, x26, :lo12:{other}",
    "6:",
    "ldr x1, ={mair}",
    "msr mair_el1, x1",
    "ldr x1, ={tcr}",
    "msr tcr_el1, x1",
    // A table of GiB is the second level: the first one's place is taken by a start with 39 bits.
    "ldr x2, ={tcr} + 9",
    "msr tcr_el1, x2",
    "msr ttbr0_el1, x23",
    "msr ttbr1_el1, x20",
    "isb",
    "tlbi vmalle1",
    "dsb nsh",
    "isb",
    "ldr x1, ={sctlr}",
    "msr sctlr_el1, x1",
    "isb",
    // Up, and off the low half.
    "ldr x2, ={image}",
    "sub x26, x26, x19",
    "add x26, x26, x2",
    "adr x1, 7f",
    "sub x1, x1, x19",
    "add x1, x1, x2",
    "br x1",
    "7:",
    "adrp x1, {tables} + 16384",
    "sub x1, x1, x2",
    "add x1, x1, x19",
    "msr ttbr0_el1, x1",
    "ldr x1, ={tcr}",
    "msr tcr_el1, x1",
    "isb",
    "tlbi vmalle1",
    "dsb nsh",
    "isb",
    "adrp x1, vectors",
    "add x1, x1, :lo12:vectors",
    "msr vbar_el1, x1",
    // The monitor moves the guest's vector registers.
    "mov x1, #0x300000",
    "msr cpacr_el1, x1",
    "isb",
    "adrp x1, {stacks}",
    "add x1, x1, :lo12:{stacks}",
    "add x2, x24, #1",
    "add x1, x1, x2, lsl #16",
    "msr spsel, #1",
    "mov sp, x1",
    "mov x0, x25",
    "mov x29, xzr",
    "mov x30, xzr",
    "br x26",
    ".ltorg",
    ".text",
    tables = sym TABLES,
    stacks = sym STACKS,
    slot = const SLOT * 8,
    image = const IMAGE,
    mair = const MAIR,
    tcr = const TCR,
    sctlr = const SCTLR,
    first = sym first,
    other = sym other,
);

unsafe extern "C" {
    /// Where a vCPU that PSCI starts begins, with the MMU off.
    pub(crate) fn other_start();
}

extern "C" fn first(loaded: u64) -> ! {
    LOADED.store(loaded, Relaxed);
    let boot = boot();
    assert!(
        boot.magic == MAGIC && boot.cpus as usize <= CPUS && loaded.is_multiple_of(IMAGE_ALIGN),
        "the monitor was started without a word on the machine: {boot:x?}"
    );
    unsafe extern "C" {
        static __end: u8;
    }
    // SAFETY: only its address is taken.
    let end = physical(&raw const __end);
    let own = loaded - IMAGE_ALIGN;
    heap::moved(HERE);
    // SAFETY: the memory behind the file is the monitor's by `Boot`, and nobody has it yet.
    unsafe {
        heap::init(abi::Span {
            at: end,
            len: own + boot.own - end,
        })
    };
    vcpu::boot(0)
}

extern "C" fn other() -> ! {
    vcpu::boot(number())
}
