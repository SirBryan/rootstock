//! The CPU in a virtual machine of its own, for the instruction tests: their addresses are fixed, and
//! some kernels give a process fewer bits of address than that.
//!
//! The machine has one vCPU and no devices. The guest's code runs at EL0. At EL1 there is only a page of
//! code that saves every register in a [`Frame`] when the guest stops, leaves the machine by a store to
//! an address with nothing behind it, and when it comes back loads the registers and returns to EL0.
//! What KVM is asked for is in its documentation, `Documentation/virt/kvm/api.rst`.

use std::arch::global_asm;
use std::ffi::{c_int, c_ulong, c_void};
use std::fs::File;
use std::io;
use std::marker::PhantomData;
use std::mem::offset_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;

use a64_tests::State;

use super::cpu::{Guest, Interrupter, Run, Stop};
use crate::Error;
use crate::memory::{Mapping, PAGE};

/// The guest's registers, and what it stopped at, as the code at EL1 keeps them.
#[repr(C, align(16))]
struct Frame {
    x: [u64; 31],
    sp: u64,
    pc: u64,
    pstate: u64,
    thread: u64,
    fpcr: u64,
    fpsr: u64,
    syndrome: u64,
    address: u64,
    v: [u128; 32],
}

global_asm!(
    ".pushsection .text.run_user_el1, \"ax\"",
    ".balign 4096",
    ".globl run_user_el1",
    "run_user_el1:",
    // From the start, with paging off: X0 to X5 are what these registers get.
    "msr ttbr0_el1, x0",
    "msr tcr_el1, x1",
    "msr mair_el1, x2",
    "adr x6, 20f",
    "msr vbar_el1, x6",
    "mov x6, #(3 << 20)",
    "msr cpacr_el1, x6", // FP for all
    "mov x6, #3",
    "msr cntkctl_el1, x6", // the counters for EL0
    "msr spsel, #1",
    "mov sp, x4",
    "isb",
    "tlbi vmalle1",
    "dsb nsh",
    "msr sctlr_el1, x3",
    "isb",
    // Into the guest.
    "10:",
    "ic iallu",
    "dsb nsh",
    "isb",
    "ldp x0, x1, [sp, {pc}]",
    "msr elr_el1, x0",
    "msr spsr_el1, x1",
    "ldp x0, x1, [sp, {thread}]",
    "msr tpidr_el0, x0",
    "msr fpcr, x1",
    "ldr x0, [sp, {fpsr}]",
    "msr fpsr, x0",
    "ldr x0, [sp, {sp}]",
    "msr sp_el0, x0",
    "add x0, sp, {v}",
    "ld1 {{v0.2d-v3.2d}}, [x0], #64",
    "ld1 {{v4.2d-v7.2d}}, [x0], #64",
    "ld1 {{v8.2d-v11.2d}}, [x0], #64",
    "ld1 {{v12.2d-v15.2d}}, [x0], #64",
    "ld1 {{v16.2d-v19.2d}}, [x0], #64",
    "ld1 {{v20.2d-v23.2d}}, [x0], #64",
    "ld1 {{v24.2d-v27.2d}}, [x0], #64",
    "ld1 {{v28.2d-v31.2d}}, [x0], #64",
    "ldp x2, x3, [sp, #16]",
    "ldp x4, x5, [sp, #32]",
    "ldp x6, x7, [sp, #48]",
    "ldp x8, x9, [sp, #64]",
    "ldp x10, x11, [sp, #80]",
    "ldp x12, x13, [sp, #96]",
    "ldp x14, x15, [sp, #112]",
    "ldp x16, x17, [sp, #128]",
    "ldp x18, x19, [sp, #144]",
    "ldp x20, x21, [sp, #160]",
    "ldp x22, x23, [sp, #176]",
    "ldp x24, x25, [sp, #192]",
    "ldp x26, x27, [sp, #208]",
    "ldp x28, x29, [sp, #224]",
    "ldr x30, [sp, #240]",
    "ldp x0, x1, [sp]",
    "eret",
    // Out of it.
    "11:",
    "stp x0, x1, [sp]",
    "stp x2, x3, [sp, #16]",
    "stp x4, x5, [sp, #32]",
    "stp x6, x7, [sp, #48]",
    "stp x8, x9, [sp, #64]",
    "stp x10, x11, [sp, #80]",
    "stp x12, x13, [sp, #96]",
    "stp x14, x15, [sp, #112]",
    "stp x16, x17, [sp, #128]",
    "stp x18, x19, [sp, #144]",
    "stp x20, x21, [sp, #160]",
    "stp x22, x23, [sp, #176]",
    "stp x24, x25, [sp, #192]",
    "stp x26, x27, [sp, #208]",
    "stp x28, x29, [sp, #224]",
    "mrs x0, sp_el0",
    "stp x30, x0, [sp, #240]",
    "add x0, sp, {v}",
    "st1 {{v0.2d-v3.2d}}, [x0], #64",
    "st1 {{v4.2d-v7.2d}}, [x0], #64",
    "st1 {{v8.2d-v11.2d}}, [x0], #64",
    "st1 {{v12.2d-v15.2d}}, [x0], #64",
    "st1 {{v16.2d-v19.2d}}, [x0], #64",
    "st1 {{v20.2d-v23.2d}}, [x0], #64",
    "st1 {{v24.2d-v27.2d}}, [x0], #64",
    "st1 {{v28.2d-v31.2d}}, [x0], #64",
    "mrs x0, elr_el1",
    "mrs x1, spsr_el1",
    "stp x0, x1, [sp, {pc}]",
    "mrs x0, tpidr_el0",
    "mrs x1, fpcr",
    "stp x0, x1, [sp, {thread}]",
    "mrs x0, fpsr",
    "mrs x1, esr_el1",
    "stp x0, x1, [sp, {fpsr}]",
    "mrs x0, far_el1",
    "str x0, [sp, {address}]",
    "mov x0, {exit}",
    "str xzr, [x0]",
    "b 10b",
    // An exception at EL1 is this file's fault, and the other address says so.
    "12:",
    "mov x0, {exit}",
    "mrs x1, elr_el1",
    "str x1, [x0, #8]",
    "b 12b",
    ".balign 2048",
    "20:",
    ".rept 8",
    ".balign 128",
    "b 12b",
    ".endr",
    ".rept 4",
    ".balign 128",
    "b 11b",
    ".endr",
    ".rept 4",
    ".balign 128",
    "b 12b",
    ".endr",
    ".globl run_user_el1_end",
    "run_user_el1_end:",
    ".popsection",
    pc = const offset_of!(Frame, pc),
    thread = const offset_of!(Frame, thread),
    fpsr = const offset_of!(Frame, fpsr),
    address = const offset_of!(Frame, address),
    sp = const offset_of!(Frame, sp),
    v = const offset_of!(Frame, v),
    exit = const EXIT,
);
const _: () = assert!(offset_of!(Frame, syndrome) == offset_of!(Frame, fpsr) + 8);
const _: () = assert!(offset_of!(Frame, fpcr) == offset_of!(Frame, thread) + 8);

unsafe extern "C" {
    static run_user_el1: [u8; 0];
    static run_user_el1_end: [u8; 0];
}

/// Physical addresses of the machine. Its memory begins with the page of EL1's code, then the frame,
/// then page tables, then what the guest has.
const MEMORY: u64 = 0x4000_0000;
const CODE_PAGES: u64 = 2;
const FRAME: u64 = CODE_PAGES * PAGE as u64;
const TABLES: u64 = FRAME + PAGE as u64;
const TABLE_PAGES: u64 = 32;
/// Nothing is here, so a store leaves the machine.
const EXIT: u64 = 0x0900_0000;

/// A page table's entry: a valid page, inner shareable, used, of ordinary memory (attribute 1).
const ENTRY: u64 = 0b11 | 1 << 2 | 0b11 << 8 | 1 << 10;
/// EL0 may read it; nobody may write it; EL0 and EL1 may not run it.
const EL0: u64 = 1 << 6;
const READ_ONLY: u64 = 1 << 7;
const NOT_EL1: u64 = 1 << 53;
const NOT_EL0: u64 = 1 << 54;
const ADDRESS: u64 = 0x0000_ffff_ffff_f000;

/// 48 bits of address in 4 KiB pages, cached tables, tags in EL0's pointers, 40 physical bits, no upper
/// half.
const TCR: u64 = 16 | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 23 | 2 << 32 | 1 << 37;
/// Attribute 0 is a device, 1 ordinary memory.
const MAIR: u64 = 0xff << 8;
/// Paging and caches on; EL0 may use DC ZVA, WFE, WFI and CTR_EL0, but no other DC or IC.
const SCTLR: u64 = 0x30d5_d99d;

const CREATE_VM: c_ulong = 0xae01;
const GET_VCPU_MMAP_SIZE: c_ulong = 0xae04;
const CREATE_VCPU: c_ulong = 0xae41;
const RUN: c_ulong = 0xae80;
const SET_USER_MEMORY_REGION: c_ulong = 0x4020_ae46;
const SET_ONE_REG: c_ulong = 0x4010_aeac;
const VCPU_INIT: c_ulong = 0x4020_aeae;
const PREFERRED_TARGET: c_ulong = 0x8020_aeaf;
const EXIT_MMIO: u32 = 6;
/// Offsets in `struct kvm_run`.
const EXIT_REASON: usize = 8;
const MMIO_ADDRESS: usize = 32;
/// The number of X0; X1 and so on follow in steps of 2, then SP and PC.
const X0: u64 = 0x6030_0000_0010_0000;
const PC: u64 = X0 + 64;

#[repr(C)]
struct Region {
    slot: u32,
    flags: u32,
    at: u64,
    size: u64,
    host: u64,
}

#[repr(C)]
struct Register {
    id: u64,
    value: *const u64,
}

#[repr(C)]
#[derive(Default)]
struct Init {
    target: u32,
    features: [u32; 7],
}

/// What a guest may do with a part of the machine's memory.
#[derive(Clone, Copy)]
pub(crate) enum Rights {
    ReadWrite,
    Run,
}

/// The machine.
pub(crate) struct Vm {
    guest: Guest,
    memory: Mapping,
    bytes: u64,
    /// Where the next table and the next page for the guest are, from the start of the memory.
    next_table: u64,
    next_page: u64,
    /// Guest addresses, and where they are in the memory.
    parts: Vec<(std::ops::Range<u64>, u64)>,
    run: *mut u8,
    started: bool,
    vcpu: OwnedFd,
    _vm: OwnedFd,
    this_thread: libc::pthread_t,
    this_thread_only: PhantomData<*const ()>,
}

fn system(attempt: &'static str) -> Error {
    Error::last(attempt, 0)
}

/// A call of KVM that takes a number or a pointer.
fn control(fd: RawFd, call: c_ulong, argument: u64, what: &'static str) -> Result<c_int, Error> {
    // SAFETY: each caller passes what the call documents, alive for as long as it takes.
    let result = unsafe { libc::ioctl(fd, call as _, argument) };
    if result < 0 {
        return Err(system(what));
    }
    Ok(result)
}

fn new_fd(fd: c_int) -> OwnedFd {
    // SAFETY: KVM has just made it, and nobody else has it.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

impl Vm {
    /// With this much memory for the guest.
    ///
    /// # Errors
    /// What the system says: for one that /dev/kvm is not there, or not for this user.
    pub(crate) fn new(guest_bytes: u64) -> Result<Vm, Error> {
        let kvm = File::options()
            .read(true)
            .write(true)
            .open("/dev/kvm")
            .map_err(|error| Error::System {
                attempt: "opening /dev/kvm",
                bytes: 0,
                error,
            })?;
        let vm = new_fd(control(
            kvm.as_raw_fd(),
            CREATE_VM,
            0,
            "making a virtual machine",
        )?);
        let first_page = TABLES + TABLE_PAGES * PAGE as u64;
        let bytes = first_page + guest_bytes;
        let memory = Mapping::guarded(bytes as usize)?;
        let region = Region {
            slot: 0,
            flags: 0,
            at: MEMORY,
            size: bytes,
            host: memory.inside().start,
        };
        let at = &raw const region as u64;
        control(
            vm.as_raw_fd(),
            SET_USER_MEMORY_REGION,
            at,
            "giving it memory",
        )?;
        let vcpu = new_fd(control(vm.as_raw_fd(), CREATE_VCPU, 0, "making a vCPU")?);
        let mut init = Init::default();
        let at = &raw mut init as u64;
        control(
            vm.as_raw_fd(),
            PREFERRED_TARGET,
            at,
            "asking for the CPU's kind",
        )?;
        control(vcpu.as_raw_fd(), VCPU_INIT, at, "starting a vCPU")?;
        let size = control(kvm.as_raw_fd(), GET_VCPU_MMAP_SIZE, 0, "asking for a size")?;
        // SAFETY: a new mapping, at an address the system chooses.
        let run = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                vcpu.as_raw_fd(),
                0,
            )
        };
        if run == libc::MAP_FAILED {
            return Err(system("mapping what a vCPU shares"));
        }
        interruptible()?;
        let mut made = Vm {
            guest: Guest::NEW,
            memory,
            bytes,
            next_table: TABLES + PAGE as u64,
            next_page: first_page,
            parts: Vec::new(),
            run: run.cast(),
            started: false,
            vcpu,
            _vm: vm,
            // SAFETY: it only asks who is running.
            this_thread: unsafe { libc::pthread_self() },
            this_thread_only: PhantomData,
        };
        made.lay_out();
        Ok(made)
    }

    /// Puts EL1's code in place, and maps it, the frame and the way out for EL1.
    fn lay_out(&mut self) {
        let (from, end) = (&raw const run_user_el1, &raw const run_user_el1_end);
        let len = end.addr() - from.addr();
        assert!(len <= CODE_PAGES as usize * PAGE, "EL1's code has grown");
        // SAFETY: the code is part of this program, and the memory is the machine's, which does not run.
        unsafe { ptr::copy_nonoverlapping(from.cast::<u8>(), self.host(0), len) };
        super::patches::fetch_again(self.host(0) as u64, len as u64);
        for page in 0..CODE_PAGES {
            let at = MEMORY + page * PAGE as u64;
            self.map(at, at, READ_ONLY | NOT_EL0);
        }
        self.map(MEMORY + FRAME, MEMORY + FRAME, NOT_EL0 | NOT_EL1);
        // A device's attribute is 0.
        self.map(EXIT, EXIT, (NOT_EL0 | NOT_EL1) ^ 1 << 2);
    }

    /// Where a part of the machine's memory is in this process.
    fn host(&self, offset: u64) -> *mut u8 {
        assert!(offset < self.bytes, "outside the machine's memory");
        (self.memory.inside().start + offset) as *mut u8
    }

    /// An entry of a page table, as a pointer.
    fn entry(&self, table: u64, index: u64) -> *mut u64 {
        self.host(table + 8 * index).cast()
    }

    /// Maps one page. The machine must not have run yet.
    fn map(&mut self, va: u64, pa: u64, flags: u64) {
        assert!(
            !self.started,
            "the CPU remembers what it has seen of the tables"
        );
        let mut table = TABLES;
        for level in (1..=3).rev() {
            let entry = self.entry(table, va >> (12 + 9 * level) & 511);
            // SAFETY: a word of the machine's memory, which does not run.
            let found = unsafe { entry.read() };
            table = if found & 1 != 0 {
                (found & ADDRESS) - MEMORY
            } else {
                let new = self.next_table;
                self.next_table += PAGE as u64;
                assert!(
                    new < TABLES + TABLE_PAGES * PAGE as u64,
                    "too few page tables"
                );
                // SAFETY: as above.
                unsafe { entry.write((MEMORY + new) | 0b11) };
                new
            };
        }
        let entry = self.entry(table, va >> 12 & 511);
        // SAFETY: as above.
        unsafe { entry.write(pa | (ENTRY ^ flags & 1 << 2) | flags & !(1 << 2)) };
    }

    /// Gives the guest zeroed memory at `range`, whole pages.
    pub(crate) fn give(&mut self, range: std::ops::Range<u64>, rights: Rights) {
        let flags = match rights {
            Rights::ReadWrite => EL0 | NOT_EL0 | NOT_EL1,
            Rights::Run => EL0 | READ_ONLY | NOT_EL1,
        };
        let from = self.next_page;
        for va in range.clone().step_by(PAGE) {
            self.map(va, MEMORY + self.next_page, flags);
            self.next_page += PAGE as u64;
        }
        assert!(self.next_page <= self.bytes, "more than the guest's memory");
        self.parts.push((range, from));
    }

    /// Lets the guest read what it was given at `range` once more, with this bit of its addresses set.
    pub(crate) fn give_again(&mut self, range: std::ops::Range<u64>, bit: u64) {
        for va in range.step_by(PAGE) {
            let from = self.place(va, PAGE) as u64 - self.host(0) as u64;
            self.map(va | bit, MEMORY + from, EL0 | READ_ONLY | NOT_EL0 | NOT_EL1);
        }
    }

    /// The place in this process of what the guest has at `va`, as long as `len` bytes are in one part.
    pub(crate) fn place(&self, va: u64, len: usize) -> *mut u8 {
        let (range, from) = self
            .parts
            .iter()
            .find(|(range, _)| range.contains(&va) && range.end - va >= len as u64)
            .unwrap_or_else(|| unreachable!("the guest has no {len} bytes at {va:#x}"));
        self.host(from + (va - range.start))
    }

    pub(crate) fn interrupter(&self) -> Interrupter {
        Interrupter::of(self.this_thread)
    }

    fn frame(&self) -> *mut Frame {
        self.host(FRAME).cast()
    }

    fn start(&mut self) -> Result<(), Error> {
        let values = [MEMORY + TABLES, TCR, MAIR, SCTLR, MEMORY + FRAME];
        let registers = (X0..).step_by(2).zip(values).chain([(PC, MEMORY)]);
        for (id, value) in registers {
            let register = Register {
                id,
                value: &raw const value,
            };
            let at = &raw const register as u64;
            control(self.vcpu.as_raw_fd(), SET_ONE_REG, at, "setting a register")?;
        }
        self.started = true;
        Ok(())
    }

    /// A word of `struct kvm_run`.
    fn shared<T: Copy>(&self, offset: usize) -> T {
        // SAFETY: the kernel's mapping is longer than the structure, and it writes it only inside RUN.
        unsafe { self.run.wrapping_add(offset).cast::<T>().read_volatile() }
    }
}

impl Run for Vm {
    fn guest(&mut self) -> &mut Guest {
        &mut self.guest
    }

    unsafe fn run(&mut self) -> Result<Stop, Error> {
        if !self.started {
            self.start()?;
        }
        let State {
            x,
            sp,
            pc,
            nzcv,
            v,
            fpcr,
            fpsr,
        } = self.guest.state;
        let frame = Frame {
            x,
            sp,
            v,
            pc,
            // EL0; the machine has no interrupts.
            pstate: nzcv.into(),
            thread: self.guest.lent,
            fpcr: fpcr.into(),
            fpsr: fpsr.into(),
            syndrome: 0,
            address: 0,
        };
        // SAFETY: the frame is the machine's, which does not run.
        unsafe { self.frame().write_volatile(frame) };
        // SAFETY: the guest reaches nothing but the machine's memory.
        let result = unsafe { libc::ioctl(self.vcpu.as_raw_fd(), RUN as _, 0) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(Stop::Lost);
            }
            return Err(system("running a vCPU"));
        }
        let (reason, address): (u32, u64) = (self.shared(EXIT_REASON), self.shared(MMIO_ADDRESS));
        if reason != EXIT_MMIO || address != EXIT {
            let what = format!("the machine ended with reason {reason} at {address:#x}");
            return Err(Error::System {
                attempt: "running a vCPU",
                bytes: 0,
                error: io::Error::other(what),
            });
        }
        // SAFETY: the machine has left, after it wrote the frame.
        let frame = unsafe { self.frame().read_volatile() };
        self.guest = Guest {
            state: State {
                x: frame.x,
                sp: frame.sp,
                pc: frame.pc,
                nzcv: frame.pstate as u32 & 0xf000_0000,
                v: frame.v,
                fpcr,
                fpsr: frame.fpsr as u32,
            },
            lent: frame.thread,
        };
        let syndrome = frame.syndrome as u32;
        Ok(match syndrome >> 26 {
            // An SVC, a BRK, and an abort of an access or of a fetch.
            0x15 => Stop::Call,
            0x3c => Stop::Breakpoint,
            0x20 | 0x22 | 0x24 | 0x26 => Stop::Fault {
                va: frame.address,
                syndrome,
            },
            _ => Stop::Undefined,
        })
    }
}

impl Drop for Vm {
    fn drop(&mut self) {
        // The mapping of `kvm_run` goes with the process: tests make one machine.
        let _ = self.run.cast::<c_void>();
    }
}

/// SIGURG gets a handler that does nothing, so that it ends a call of the kernel.
fn interruptible() -> Result<(), Error> {
    extern "C" fn nothing(_: c_int) {}
    let handler: extern "C" fn(c_int) = nothing;
    // SAFETY: all-zero is a valid sigaction, without SA_RESTART.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler as usize;
    // SAFETY: the handler touches nothing.
    if unsafe { libc::sigaction(libc::SIGURG, &raw const action, ptr::null_mut()) } != 0 {
        return Err(system("a signal's handler"));
    }
    Ok(())
}
