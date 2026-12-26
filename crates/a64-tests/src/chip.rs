//! The CPU this process runs on, as a [`Machine`]: an ARM Mac.
//!
//! A case has every register for itself, so there is none left to come and go by. Signals do it
//! instead: a handler gets all registers of what it interrupted and may change them. The first
//! signal, raised by the process itself, puts the case's registers in place of its own; what ends
//! the case (a breakpoint after the words, a fault, an undefined word) is the second, which saves
//! the case's and puts the process's back.

use std::ffi::{c_int, c_void};
use std::io;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

use a64::decode;

use crate::{CODE_AT, Machine, Outcome, State, WINDOW_AT, WINDOW_BYTES, Window};

/// The bytes mapped for words, a page as the window is.
const CODE_BYTES: usize = 16384;
/// BRK #0, which stands wherever there is no word of the case.
const BRK: u32 = 0xd420_0000;
/// What ends a case.
const ENDS: [c_int; 5] = [
    libc::SIGTRAP,
    libc::SIGILL,
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGALRM,
];
/// The seconds after which a case is taken to be endless. Others need far less than one.
const LIMIT: u32 = 2;
const STACK_BYTES: usize = 64 * 1024;

unsafe extern "C" {
    fn sys_icache_invalidate(start: *mut c_void, bytes: usize);
}

/// The process's CPU. There is one at a time: signals are the whole process's.
#[derive(Debug)]
pub struct Chip(());

/// What the handler works on while a case runs.
struct Running {
    case: State,
    /// The process's own registers, while the case has them.
    own: Option<Registers>,
    signal: c_int,
    /// The address and syndrome of a fault.
    far: u64,
    esr: u32,
}

#[derive(Clone, Copy)]
struct Registers {
    general: libc::__darwin_arm_thread_state64,
    vector: libc::__darwin_arm_neon_state64,
}

/// The case being run, or null.
static RUNNING: AtomicPtr<Running> = AtomicPtr::new(ptr::null_mut());

fn check(result: c_int, what: &str) -> io::Result<()> {
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    Err(io::Error::new(error.kind(), format!("{what}: {error}")))
}

/// Maps a page at a fixed address where nothing of the process is.
fn map(at: u64, bytes: usize) -> io::Result<()> {
    let (protection, flags) = (
        libc::PROT_READ | libc::PROT_WRITE,
        libc::MAP_PRIVATE | libc::MAP_ANON,
    );
    // SAFETY: without MAP_FIXED the address is a wish, so no mapping of the process is replaced.
    let got = unsafe { libc::mmap(at as *mut c_void, bytes, protection, flags, -1, 0) };
    if got as u64 == at {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{at:#x} is not free: mapped {got:?}"
    )))
}

impl Chip {
    /// Maps the window and the words' page, and takes over the signals.
    ///
    /// # Errors
    /// Where the system refuses, or there is a `Chip` already.
    pub fn new() -> io::Result<Chip> {
        map(WINDOW_AT, WINDOW_BYTES)?;
        map(CODE_AT, CODE_BYTES)?;
        // SAFETY: the page was mapped just now, is writable, and nothing else knows of it.
        let page = unsafe { std::slice::from_raw_parts_mut(CODE_AT as *mut u32, CODE_BYTES / 4) };
        page.fill(BRK);
        let stack = Box::leak(vec![0u8; STACK_BYTES].into_boxed_slice());
        let on = libc::stack_t {
            ss_sp: stack.as_mut_ptr().cast(),
            ss_size: STACK_BYTES,
            ss_flags: 0,
        };
        // SAFETY: `stack` is never given back.
        let result = unsafe { libc::sigaltstack(&on, ptr::null_mut()) };
        check(result, "a stack for signals")?;
        let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = on_signal;
        // SAFETY: all-zero is a valid sigaction, with an empty mask.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handler as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        for signal in ENDS.into_iter().chain([libc::SIGUSR1]) {
            // SAFETY: the handler touches only RUNNING and its arguments.
            let result = unsafe { libc::sigaction(signal, &action, ptr::null_mut()) };
            check(result, "a signal's handler")?;
        }
        Ok(Chip(()))
    }
}

/// Lets the page of words be written, or run.
fn protect(writable: bool) {
    let access = if writable {
        libc::PROT_WRITE
    } else {
        libc::PROT_EXEC
    };
    // SAFETY: this is the page `Chip::new` mapped; nothing runs in it now.
    let result =
        unsafe { libc::mprotect(CODE_AT as *mut c_void, CODE_BYTES, libc::PROT_READ | access) };
    assert_eq!(
        result,
        0,
        "the page of words: {}",
        io::Error::last_os_error()
    );
}

/// Writes words at an address in their page and lets them run.
fn place(words: &[u32], at: u64) {
    let bytes = 4 * words.len() as u64;
    let inside = at
        .checked_sub(CODE_AT)
        .is_some_and(|offset| offset.is_multiple_of(4) && offset + bytes < CODE_BYTES as u64);
    assert!(inside, "{} words at {at:#x}", words.len());
    protect(true);
    // SAFETY: the page is this module's alone, and they are inside it.
    unsafe { ptr::copy_nonoverlapping(words.as_ptr(), at as *mut u32, words.len()) };
    protect(false);
    // SAFETY: the page is mapped.
    unsafe { sys_icache_invalidate(at as *mut c_void, 4 * words.len()) };
}

impl Machine for Chip {
    fn run(&mut self, words: &[u32], state: &mut State, memory: &mut Window<'_>) -> Outcome {
        assert_eq!(memory.at, WINDOW_AT, "a window at another address");
        let at = state.pc;
        place(words, at);
        // SAFETY: the window's page is mapped, writable, as long as the bytes, and not theirs.
        unsafe {
            ptr::copy_nonoverlapping(memory.bytes.as_ptr(), WINDOW_AT as *mut u8, WINDOW_BYTES)
        };
        let mut running = Running {
            case: *state,
            own: None,
            signal: 0,
            far: 0,
            esr: 0,
        };
        RUNNING.store(&raw mut running, Ordering::SeqCst);
        // SAFETY: has the system send a signal this process handles.
        unsafe { libc::alarm(LIMIT) };
        // SAFETY: raises a signal this process handles; its handler runs the case.
        unsafe { libc::raise(libc::SIGUSR1) };
        // SAFETY: as above, takes it back.
        unsafe { libc::alarm(0) };
        RUNNING.store(ptr::null_mut(), Ordering::SeqCst);
        // SAFETY: as above; the case has ended, so nothing writes the page now.
        unsafe {
            ptr::copy_nonoverlapping(
                WINDOW_AT as *const u8,
                memory.bytes.as_mut_ptr(),
                WINDOW_BYTES,
            )
        };
        place(&vec![BRK; words.len()], at);

        // The system clears x18 when it likes.
        running.case.x[18] = state.x[18];
        let before = std::mem::replace(state, running.case);
        let inside = (at..at + 4 * words.len() as u64).contains(&state.pc);
        match running.signal {
            libc::SIGALRM => Outcome::Endless,
            _ if !inside => Outcome::Done,
            libc::SIGILL => Outcome::Undefined,
            libc::SIGTRAP => Outcome::Exception(running.esr),
            // DFSC says "alignment"; only what `Outcome` promises is kept.
            _ if running.esr & 0x3f == 0x21 => {
                Outcome::Exception(running.esr & (0x3f << 26 | 1 << 25 | 1 << 6 | 0x3f))
            }
            _ => {
                // Bit 6 of a data abort's syndrome is set for a write. Atomics have it clear where
                // they could not even read; here they count as stores.
                let inst = decode(words[(state.pc - at) as usize / 4]);
                let is_atomic = inst
                    .access()
                    .is_some_and(|access| access.load && access.store);
                // ARM lets a load that faults have changed the registers it loads, and one of
                // several vector registers does.
                let defs = inst.defs();
                for n in (0..32).filter(|&n| defs.v >> n & 1 != 0) {
                    state.v[n] = before.v[n];
                }
                Outcome::Fault {
                    va: running.far,
                    write: is_atomic || running.esr >> 6 & 1 != 0,
                }
            }
        }
    }
}

extern "C" fn on_signal(signal: c_int, _: *mut libc::siginfo_t, context: *mut c_void) {
    let context: *mut libc::ucontext_t = context.cast();
    // SAFETY: the system passes a valid context.
    let registers = unsafe { (*context).uc_mcontext };
    // SAFETY: it points at the registers, which this handler has for itself.
    let registers = unsafe { &mut *registers };
    // SAFETY: null, or the `Running` on the stack of the `run` that raised the first signal, which
    // does nothing until the handler has put it back.
    let Some(running) = (unsafe { RUNNING.load(Ordering::SeqCst).as_mut() }) else {
        if signal == libc::SIGALRM {
            // The case ended just before.
            return;
        }
        // A fault of the process's own: let it end as it would have.
        // SAFETY: SIG_DFL is a valid handler for any of these signals.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
        return;
    };
    let current = Registers {
        general: registers.__ss,
        vector: registers.__ns,
    };
    match running.own.take() {
        None => {
            running.own = Some(current);
            let case = &running.case;
            let general = &mut registers.__ss;
            general.__x.copy_from_slice(&case.x[..29]);
            (general.__fp, general.__lr) = (case.x[29], case.x[30]);
            (general.__sp, general.__pc) = (case.sp, case.pc);
            general.__cpsr = general.__cpsr & 0x0fff_ffff | case.nzcv;
            let vector = &mut registers.__ns;
            vector.__v = case.v;
            (vector.__fpcr, vector.__fpsr) = (case.fpcr, case.fpsr);
        }
        Some(own) => {
            let Registers { general, vector } = current;
            let case = &mut running.case;
            case.x[..29].copy_from_slice(&general.__x);
            (case.x[29], case.x[30]) = (general.__fp, general.__lr);
            (case.sp, case.pc) = (general.__sp, general.__pc);
            case.nzcv = general.__cpsr & 0xf000_0000;
            case.v = vector.__v;
            (case.fpcr, case.fpsr) = (vector.__fpcr, vector.__fpsr);
            running.signal = signal;
            (running.far, running.esr) = (registers.__es.__far, registers.__es.__esr);
            (registers.__ss, registers.__ns) = (own.general, own.vector);
        }
    }
}
