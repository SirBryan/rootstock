//! Running a static arm64 Linux program.

use std::fmt;
use std::ops::Range;

use a64::{Inst, SysReg, decode};
use linux_user::{
    Ending, Fault, Image, LoadError, Machine, Memory, Os, Outcome, PageSize, Process, Program,
    Refused, Rights,
};
use runtime::{Access, Undone};
use state::Vcpu;

use super::by_other_means::{Hand, get, set};
use super::cpu::{Cpu, Run, Stop, UNALIGNED};
use super::patches::{Met, Own, Patches, fetch_again};
use crate::Error;
use crate::end::{End, SIGBUS, SIGILL, SIGSEGV, SIGTRAP};
use crate::guest::Guest;
use crate::memory::PAGE;

/// Where a program's memory is, but for what its file puts elsewhere: 64 GiB where Linux puts nothing
/// of a process, also where it gives one no more than 39 bits of address.
const ARENA: Range<u64> = 0x40_0000_0000..0x50_0000_0000;
/// Bytes for stubs, most of a branch's reach from a program that is small.
const STUBS: u64 = 16 << 20;
/// Nothing lies below: the kernel keeps it so.
const LOWEST: u64 = 0x1_0000;
/// The end of the addresses that a program may name for itself, and where this one is (`build.rs`).
/// The program's system calls are known by their address.
const FIXED_END: u64 = 0xc000_0000;
/// The CPU's lines of cache, which programs are told of by the CPU itself.
const LINE: u64 = 64;

/// Why a program did not run to its end.
#[derive(Debug)]
pub enum RunError {
    /// This process could not make room for it.
    Host(Error),
    /// Its file can't be loaded.
    Load(LoadError),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Host(error) => error.fmt(f),
            RunError::Load(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for RunError {}

impl From<Error> for RunError {
    fn from(error: Error) -> RunError {
        RunError::Host(error)
    }
}

/// Guest memory whose code has replaced words.
struct Patched {
    guest: Guest,
    patches: Patches<Own>,
}

impl Patched {
    /// The pages at `range` have other rights now.
    fn turned(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused> {
        let turned = if rights.execute {
            self.patches.runs(range)
        } else {
            self.patches.rests(range)
        };
        turned.map_err(|_| Refused)
    }
}

impl Memory for Patched {
    fn read(&mut self, address: u64, to: &mut [u8]) -> Result<(), Fault> {
        self.guest.read(address, to).map_err(|_| Fault)
    }

    fn write(&mut self, address: u64, from: &[u8]) -> Result<(), Fault> {
        self.guest.write(address, from).map_err(|_| Fault)
    }

    fn map(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused> {
        self.guest.map(range.clone(), rights).map_err(|_| Refused)?;
        self.patches.forget(range);
        Ok(())
    }

    fn unmap(&mut self, range: Range<u64>) -> Result<(), Refused> {
        self.guest.unmap(range.clone()).map_err(|_| Refused)?;
        self.patches.forget(range);
        Ok(())
    }

    fn protect(&mut self, range: Range<u64>, rights: Rights) -> Result<(), Refused> {
        self.guest
            .protect(range.clone(), rights)
            .map_err(|_| Refused)?;
        self.turned(range, rights)
    }

    fn relocate(&mut self, from: Range<u64>, to: Range<u64>) -> Result<(), Refused> {
        self.guest
            .relocate(from.clone(), to.clone())
            .map_err(|_| Refused)?;
        self.patches.forget(from);
        self.patches.forget(to);
        Ok(())
    }
}

/// Its accesses by hand.
impl runtime::Memory for Patched {
    fn read(&mut self, _: &Vcpu, va: u64, to: &mut [u8]) -> Result<(), u64> {
        self.guest.read(va, to)
    }

    fn write(&mut self, _: &Vcpu, va: u64, from: &[u8]) -> Result<(), u64> {
        self.guest.write(va, from)
    }

    fn exchange(
        &mut self,
        _: &Vcpu,
        va: u64,
        bytes: usize,
        old: u128,
        new: u128,
    ) -> Result<u128, Undone> {
        self.guest
            .exchange(va, bytes, old, new)
            .map_err(|va| Undone::Fault(Access { va, write: true }))
    }
}

/// Runs a program to its end. A process runs one, as the addresses are fixed.
///
/// `hwcap` is AT_HWCAP and AT_HWCAP2: what the program is told that the CPU has.
///
/// # Errors
/// The program does not start, or the system refuses something on the way.
pub fn run(program: &Program<'_>, hwcap: [u64; 2], os: &mut impl Os) -> Result<End, RunError> {
    let page = PageSize::K16;
    let image = Image::parse(program.file, page).map_err(|e| RunError::Load(e.into()))?;
    let (mut arena, stubs) = (ARENA, ARENA.start..ARENA.start + STUBS);
    let stubs = if image.movable.is_some() {
        arena.start = stubs.end;
        stubs
    } else {
        let at = |range: Option<u64>| range.unwrap_or(0) & !(page.bytes() - 1);
        let start = at(image.segments.first().map(|segment| segment.range.start));
        let end = at(image.segments.last().map(|segment| segment.range.end));
        if end >= FIXED_END || start < LOWEST + 4 * PAGE as u64 {
            return Err(Error::Taken(start..end).into());
        }
        LOWEST.max(start.saturating_sub(STUBS))..start
    };
    let mut memory = Patched {
        guest: Guest::new(arena.clone())?,
        patches: Patches::new(Own::new(stubs.clone())?, stubs),
    };
    let machine = Machine {
        page,
        arena,
        hwcap: hwcap[0],
        hwcap2: hwcap[1],
    };
    let (mut process, start) =
        Process::load(&machine, program, &mut memory, os).map_err(RunError::Load)?;
    let mut cpu = Cpu::new()?;
    let state = &mut cpu.guest().state;
    (state.pc, state.sp) = (start.pc, start.sp);
    catch_calls()?;
    let end = until_the_end(&mut cpu, &mut memory, &mut process, os)?;
    Ok(end)
}

fn until_the_end(
    cpu: &mut Cpu,
    memory: &mut Patched,
    process: &mut Process,
    os: &mut impl Os,
) -> Result<End, Error> {
    let mut hand = Hand::new();
    loop {
        // SAFETY: a wild access of the program can hit this process's own memory, whose addresses it
        // has no way to know: this is a test host, and no sandbox.
        let stop = unsafe { cpu.run()? };
        // SAFETY: as above.
        unsafe { memory.patches.leave(cpu)? };
        let state = &mut cpu.guest().state;
        let pc = state.pc;
        let signal = |number, va, undefined| {
            Ok(End::Signal {
                number,
                pc,
                va,
                undefined,
            })
        };
        match stop {
            Stop::Interrupted | Stop::Lost => {}
            Stop::Breakpoint => return signal(SIGTRAP, None, None),
            Stop::Fault { va, syndrome } => {
                if syndrome & 0x3f != UNALIGNED {
                    return signal(SIGSEGV, Some(va), None);
                }
                let word = memory.patches.word(pc);
                match hand.access(state, word, memory) {
                    Ok(()) if hand.has_exclusive() => memory.patches.see_clrex()?,
                    Ok(()) => {}
                    Err(Undone::Fault(Access { va, .. })) => {
                        return signal(SIGSEGV, Some(va), None);
                    }
                    Err(Undone::Unaligned(_) | Undone::Unknown) => {
                        return signal(SIGBUS, Some(va), None);
                    }
                }
            }
            Stop::Call => {
                let x = &mut state.x;
                let arguments = [x[0], x[1], x[2], x[3], x[4], x[5]];
                match process.call(memory, os, x[8], arguments) {
                    Outcome::Return(value) => x[0] = value,
                    Outcome::Ended(Ending::Status(status)) => return Ok(End::Status(status)),
                    Outcome::Ended(Ending::Signal(number)) => return signal(number, None, None),
                }
            }
            Stop::Undefined => {
                let Met::Trap(word) = memory.patches.meet(pc)? else {
                    continue;
                };
                if hand.operate(state, word) {
                    memory.patches.follow_fpcr(state.fpcr)?;
                    continue;
                }
                match decode(word) {
                    Inst::Mrs { rt, reg } if reg == SysReg::CTR_EL0 => {
                        set(state, rt, caches());
                        state.pc += 4;
                    }
                    Inst::Mrs { rt, reg } if reg == SysReg::DCZID_EL0 => {
                        // DC ZVA clears 64 bytes, as here.
                        set(state, rt, 4);
                        state.pc += 4;
                    }
                    // Those of program level: DC, which this CPU's caches need too, and IC IVAU.
                    Inst::Sys { op, rt } if op.op1() == 3 && op.crn() == 7 => {
                        let line = get(state, rt) & !(LINE - 1);
                        state.pc += 4;
                        // Of what doesn't run yet this is asked once it does.
                        if op.crm() == 5 && memory.guest.runs(line) {
                            memory.patches.changed(line..line + LINE)?;
                            fetch_again(line, LINE);
                        }
                    }
                    _ => return signal(SIGILL, None, Some(word)),
                }
            }
        }
    }
}

/// CTR_EL0: lines of 64 bytes; new code needs `ic`, but no `dc`, as what does `ic` here does both.
fn caches() -> u64 {
    1 << 31 | 1 << 28 | 4 << 24 | 4 << 20 | 4 << 16 | 3 << 14 | 4
}

/// Has the kernel answer every `SVC` from the guest's addresses with SIGSYS, from now on.
fn catch_calls() -> Result<(), Error> {
    use libc::{
        BPF_ABS, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W, SECCOMP_RET_ALLOW,
        SECCOMP_RET_TRAP, sock_filter,
    };
    let word = |code: u32, k: u32| sock_filter {
        code: code as u16,
        jt: 0,
        jf: 0,
        k,
    };
    let jump = |code: u32, k: u32, jt: u8, jf: u8| sock_filter {
        code: (BPF_JMP | code | BPF_K) as u16,
        jt,
        jf,
        k,
    };
    // The halves of `seccomp_data.instruction_pointer`.
    let (lower, upper) = (8, 12);
    let mut filter = [
        word(BPF_LD | BPF_W | BPF_ABS, upper),
        jump(BPF_JEQ, 0, 2, 0),
        jump(BPF_JGE, (ARENA.end >> 32) as u32, 4, 0),
        jump(BPF_JGE, (ARENA.start >> 32) as u32, 2, 3),
        word(BPF_LD | BPF_W | BPF_ABS, lower),
        jump(BPF_JGE, FIXED_END as u32, 1, 0),
        word(BPF_RET | BPF_K, SECCOMP_RET_TRAP),
        word(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    ];
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    // SAFETY: it takes numbers alone.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(Error::last("giving up new rights", 0));
    }
    let mode = libc::SECCOMP_MODE_FILTER;
    // SAFETY: the filter is whole, and the kernel copies it.
    if unsafe { libc::prctl(libc::PR_SET_SECCOMP, mode, &raw const program) } != 0 {
        return Err(Error::last("a filter for system calls", 0));
    }
    Ok(())
}
