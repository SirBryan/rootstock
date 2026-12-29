//! Text for the VMM, and the end after a fault of our own.
use crate::lock::Lock;
use crate::{percpu, x86};
use core::fmt::{Arguments, Write};
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering::*};

static SHARED: AtomicPtr<abi::Shared> = AtomicPtr::new(core::ptr::null_mut());
static WRITER: Lock<()> = Lock::new(());

/// The page shared with the VMM.
pub(crate) fn shared() -> &'static abi::Shared {
    // SAFETY: `set_shared` is the first thing the first vCPU does, and the page stays for good.
    unsafe { &*SHARED.load(Acquire) }
}

/// # Safety
/// The page is mapped at `at` for as long as this is the last call.
pub(crate) unsafe fn set_shared(at: *mut u8) {
    SHARED.store(at.cast(), Release);
}

struct Text;

impl Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let shared = shared();
        let mut end = shared.log_end.load(Relaxed);
        for &b in s.as_bytes() {
            let at = shared.log.0[end as usize % abi::LOG_LEN].get();
            // SAFETY: the writer's lock is held, and the VMM reads bytes before `log_end` alone.
            unsafe { at.write_volatile(b) };
            end += 1;
        }
        shared.log_end.store(end, Release);
        Ok(())
    }
}

fn write(text: Arguments) {
    // `Text` does not fail, and there is nobody to tell if a formatter does.
    let _ = Text.write_fmt(format_args!("{text}\n"));
}

/// One line for the VMM's log. Leaves the virtual machine, so nothing hot calls it.
///
/// The VMM may take as long as it likes, 1.9 s once, on a host that fetched its memory from a disk. So the next writer doesn't wait for that, unless
/// what the VMM has still to take fills half of the place for it.
pub(crate) fn say(text: Arguments) {
    /// Up to where the VMM has taken it, as `log_end` counts.
    static TAKEN: AtomicU64 = AtomicU64::new(0);
    let writer = WRITER.lock();
    write(text);
    let end = shared().log_end.load(Relaxed);
    let stays = end.saturating_sub(TAKEN.load(Acquire)) > abi::LOG_LEN as u64 / 2;
    let writer = stays.then_some(writer);
    x86::call_vmm(abi::Call::Log);
    TAKEN.fetch_max(end, Release);
    drop(writer);
}

macro_rules! log {
    ($($t:tt)*) => { $crate::log::say(format_args!($($t)*)) };
}
pub(crate) use log;

/// The monitor cannot go on: says why, stops the machine, and never returns. Works on any stack,
/// whoever holds the log.
pub(crate) fn crash(why: Arguments) -> ! {
    /// The number of the first vCPU to come here, plus one.
    static FIRST: AtomicU32 = AtomicU32::new(0);
    let me = percpu::number() + 1;
    if !SHARED.load(Acquire).is_null() {
        match FIRST.compare_exchange(0, me, AcqRel, Acquire) {
            Ok(_) => last_line(format_args!("monitor: crash on cpu {}: {why}", me - 1)),
            // A fault in the lines above, on the way here: end without more words.
            Err(first) if first == me => {}
            // The first one's message is on its way, and stopping the machine now would cut it off.
            Err(_) => x86::halt(),
        }
    }
    x86::call_vmm(abi::Call::Crash);
    x86::halt()
}

/// A line that doesn't wait for ever: the holder of the lock may be this vCPU, in the middle of one.
#[expect(
    clippy::disallowed_methods,
    reason = "the machine is at its end, and it gives up"
)]
fn last_line(text: Arguments) {
    for _ in 0..1_000_000 {
        if !WRITER.held() {
            break;
        }
        core::hint::spin_loop();
    }
    write(text);
    x86::call_vmm(abi::Call::Log);
}
