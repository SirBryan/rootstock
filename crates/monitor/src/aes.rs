//! The [`aes`] engine of a machine for macOS, which answers here and does its work with the CPU's own instructions, until it is asked for
//! something it doesn't know: from then on it is the VMM's.
//!
//! What a command does to memory is left as a job, as the access that ends the command is in the middle of a walk that others may wait for.
//! The vCPU does it behind that ([`finish`]). If another vCPU gets to the engine before, that one does it: the lock says who, and nothing
//! is seen of the engine in between. That one may be inside of `by_hand_with`, where a vCPU else waits for no other. It is no circle:
//! whoever has the lock waits for no vCPU, only for the VMM. So it costs time alone, for one job of up to 16 KiB, and macOS, whose vCPUs take
//! turns with the engine, never comes to it.
use core::sync::atomic::{AtomicBool, Ordering::*};

use aes::{Done, Engine, Job, KEYS, Key};

use crate::lock::{Held, Lock, Once};
use crate::system::{Said, once};
use crate::{guest, log, system};

struct Own {
    /// Where it is, in ARM-physical addresses, and its interrupt.
    at: u64,
    spi: u32,
    engine: Lock<Engine>,
}

static OWN: Once<Option<Own>> = Once::new();
/// There may be a job.
static JOB: AtomicBool = AtomicBool::new(false);

/// Takes the engine and its keys out of the boot block, where they are not left. The first vCPU calls it once.
pub(crate) fn take(engine: &mut abi::Engine) {
    let mut keys = [const { None }; KEYS];
    for (place, key) in keys.iter_mut().zip(&engine.key).take(engine.keys as usize) {
        *place = (key.bits == 256).then(|| Key::new(key.name, &key.key));
    }
    OWN.set((engine.at != 0).then(|| Own {
        at: engine.at,
        spi: engine.spi,
        engine: Lock::new(Engine::new(keys)),
    }));
    // Where it is stays, as a machine that is saved has to go on in one with the same.
    let place = abi::Engine {
        at: engine.at,
        spi: engine.spi,
        ..Default::default()
    };
    // SAFETY: a reference. Volatile, as nobody reads the keys again, and so the compiler might leave them there.
    unsafe { core::ptr::write_volatile(engine, place) };
}

/// The engine as it is, for a machine that is saved. `None`: a command has left something to do.
pub(crate) fn state() -> Option<aes::State> {
    match OWN.get() {
        Some(own) => own.engine.lock().state(),
        None => Some(aes::State::default()),
    }
}

/// Makes it another one. `false`: this one can't be like that.
pub(crate) fn set_state(state: &aes::State) -> bool {
    match OWN.get() {
        Some(own) => own.engine.lock().set_state(state),
        None => *state == aes::State::default(),
    }
}

/// Whether the engine is at `pa`.
pub(crate) fn has(pa: u64) -> bool {
    find(pa).is_some()
}

fn find(pa: u64) -> Option<(&'static Own, u32)> {
    let own = OWN.get().as_ref()?;
    let offset = pa.wrapping_sub(own.at);
    (offset < aes::LEN).then_some((own, offset as u32))
}

/// What [`quick`] has to say.
pub(crate) enum Quick {
    /// It is done, and this is what was read.
    Here(u64),
    /// The VMM is to be asked.
    Vmms,
    /// It takes [`access`]. Nothing has been done.
    Long,
}

/// Reads or, with a `value`, writes a register if that is all there is to it.
pub(crate) fn quick(pa: u64, bytes: usize, value: Option<u64>) -> Quick {
    let Some((own, offset)) = find(pa) else {
        return Quick::Vmms;
    };
    let mut engine = own.engine.lock();
    if engine.passes() {
        return Quick::Vmms;
    }
    if JOB.load(Relaxed)
        || bytes != 4
        || value.is_some_and(|value| !engine.is_quick(offset, value as u32))
    {
        return Quick::Long;
    }
    let done = match value {
        Some(value) => engine.write(offset, bytes, value as u32, |_, _| false),
        None => engine.read(offset, bytes),
    };
    match done {
        Done::Here(value) => Quick::Here(value.into()),
        Done::Line(_) | Done::Passed => Quick::Long,
    }
}

/// Reads or, with a `value`, writes `bytes` of it. `None`: nothing of it is at `pa`, or the VMM is to be asked.
pub(crate) fn access(pa: u64, bytes: usize, value: Option<u64>) -> Option<u64> {
    let (own, offset) = find(pa)?;
    let mut engine = own.engine.lock();
    work(&mut engine);
    let done = match value {
        Some(value) => engine.write(offset, bytes, value as u32, |at, len| {
            guest::span(at, len).is_some()
        }),
        None => engine.read(offset, bytes),
    };
    if engine.has_job() {
        JOB.store(true, Relaxed);
    }
    let line = match done {
        Done::Here(value) => return Some(value.into()),
        Done::Line(high) => high,
        Done::Passed if engine.passes() => return None,
        Done::Passed => false,
    };
    // Under the lock, so that the last change is what stays.
    let was = set_line(own.spi, line);
    if done == Done::Passed {
        for &(offset, value) in engine.hand_over().writes() {
            guest::device(own.at + u64::from(offset), 4, Some(value.into()));
        }
        once(
            Said::Aes,
            format_args!(
                "the AES engine is the VMM's from an access to {offset:#x} on: {:x?}",
                engine.refused()
            ),
        );
    }
    drop(engine);
    if was != line {
        system::moved(own.spi);
    }
    (done != Done::Passed).then_some(0)
}

/// Whether [`finish`] may have something to do. Asked for every access by hand.
pub(crate) fn has_job() -> bool {
    JOB.load(Relaxed)
}

/// Does what a command has left, if nobody else has.
#[cold]
pub(crate) fn finish() {
    if let Some(own) = OWN.get() {
        work(&mut own.engine.lock());
    }
}

fn work(engine: &mut Held<Engine>) {
    let Some(job) = engine.job() else { return };
    JOB.store(false, Relaxed);
    let place = |at: u64, len: usize| {
        guest::span(at, len as u64).unwrap_or_else(|| {
            log::crash(format_args!(
                "the AES engine has {len} bytes at {at:#x}, which are not in the RAM"
            ))
        })
    };
    match job {
        Job::Cipher {
            key,
            encrypts,
            mut chain,
            from,
            to,
            len,
        } => {
            let len = len as usize;
            let (from, to, blocks) = (place(from, len), place(to, len), len / aes::cipher::BLOCK);
            let Some(schedule) = engine.schedule(key, encrypts) else {
                return;
            };
            let cipher = if encrypts {
                aes::cipher::encrypt
            } else {
                aes::cipher::decrypt
            };
            // SAFETY: the RAM is mapped for good, and no reference of ours is to it. The engine takes no data that lies over itself, and
            // the start has made sure of the instructions.
            unsafe { cipher(schedule, &mut chain, from, to, blocks) };
        }
        Job::Store { chain, to } => {
            // SAFETY: as above.
            unsafe {
                place(to, chain.len())
                    .cast::<[u8; 16]>()
                    .write_volatile(chain)
            };
        }
    }
}

/// Changes a line of the VMM's, and says what it was.
fn set_line(spi: u32, high: bool) -> bool {
    let (shared, word, bit) = (log::shared(), spi as usize / 64, 1 << (spi % 64));
    let (Some(level), Some(raised)) = (shared.level.get(word), shared.raised.get(word)) else {
        return high;
    };
    if !high {
        return level.fetch_and(!bit, SeqCst) & bit != 0;
    }
    let was = level.fetch_or(bit, SeqCst) & bit != 0;
    if !was {
        raised.fetch_or(bit, SeqCst);
    }
    was
}
