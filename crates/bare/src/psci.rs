//! The calls to the machine's firmware, by `hvc`.
use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

use crate::cases::now;
use crate::gic;

const CPU_OFF: u64 = 0x8400_0002;
pub(crate) const CPU_SUSPEND: u64 = 0xc400_0001;
pub(crate) const CPU_ON: u64 = 0xc400_0003;
pub(crate) const AFFINITY_INFO: u64 = 0xc400_0004;
const SYSTEM_OFF: u64 = 0x8400_0008;

/// A call with up to three arguments, by Arm's calling convention for such calls.
pub(crate) fn call(function: u64, arguments: [u64; 3]) -> u64 {
    let [a, b, c] = arguments;
    let answer;
    // SAFETY: the convention lets the firmware change x0 to x17 and nothing else.
    unsafe {
        asm!("hvc #0", inout("x0") function => answer, inout("x1") a => _, inout("x2") b => _,
            inout("x3") c => _, clobber_abi("C"))
    };
    answer
}

/// For how many seconds the machine rests before it is switched off, and where a case [rests](rest) in between.
pub(crate) static RESTS: AtomicU64 = AtomicU64::new(0);

/// Switches the machine off.
pub(crate) fn off() -> ! {
    rest();
    call(SYSTEM_OFF, [0; 3]);
    end()
}

/// Has nothing to do for as long as the machine [rests](RESTS), but wakes up each millisecond, as kernels do. False if it is to do no such thing.
pub(crate) fn rest() -> bool {
    let seconds = RESTS.load(SeqCst);
    if seconds == 0 {
        return false;
    }
    let second = read!("cntfrq_el0");
    let end = now() + seconds * second;
    gic::start();
    gic::join();
    gic::mark(gic::ENABLE, gic::VIRTUAL);
    while now() < end {
        // Its line goes down, for the interrupt is never taken.
        set!("cntv_tval_el0", second / 1000);
        set!("cntv_ctl_el0", 1);
        // SAFETY: waits for the interrupt, which is masked and ends it all the same.
        unsafe { asm!("msr daifset, #2", "wfi", options(nomem, nostack)) };
    }
    // Programs that run from here on don't mask it.
    set!("cntv_ctl_el0", 0);
    true
}

/// Switches on another vCPU, which finds its way by [`programs::other`](crate::programs::other).
pub(crate) fn start(cpu: u64) {
    // It starts with the MMU off.
    let entry = crate::mmu::physical(crate::start::other_start as *const ());
    let answer = call(CPU_ON, [cpu, entry, cpu]);
    if answer != 0 {
        say!("switching on vCPU {cpu}: {:x}", answer);
    }
}

/// Switches this vCPU off.
pub(crate) fn cpu_off() -> ! {
    call(CPU_OFF, [0; 3]);
    say!("a vCPU came back from CPU_OFF");
    off()
}

fn end() -> ! {
    loop {
        // SAFETY: waits, which is all there is left to do.
        unsafe { asm!("wfi") };
    }
}
