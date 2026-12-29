//! Who waits for which lock, for how long, and who had it. The place that takes a lock names it, and the holder's says in which step he was.
//! Without the feature `counts` nothing here has a size, and every call is empty.
#[cfg(any(test, feature = "counts"))]
use core::panic::Location;
#[cfg(any(test, feature = "counts"))]
use core::ptr::null_mut;
#[cfg(any(test, feature = "counts"))]
use core::sync::atomic::{AtomicPtr, AtomicU64, Ordering::*};

/// The place where a lock was taken last: a part of the lock.
pub struct Holder {
    #[cfg(any(test, feature = "counts"))]
    at: AtomicPtr<Location<'static>>,
}

/// A wait that goes on.
#[must_use]
pub struct Wait {
    #[cfg(any(test, feature = "counts"))]
    here: &'static Location<'static>,
    #[cfg(any(test, feature = "counts"))]
    holder: *mut Location<'static>,
    #[cfg(any(test, feature = "counts"))]
    since: u64,
}

impl Holder {
    #[must_use]
    #[expect(clippy::new_without_default, reason = "a lock is made in a constant")]
    pub const fn new() -> Holder {
        Holder {
            #[cfg(any(test, feature = "counts"))]
            at: AtomicPtr::new(null_mut()),
        }
    }

    /// The caller has the lock now.
    #[cfg_attr(any(test, feature = "counts"), track_caller)]
    #[inline(always)]
    pub fn takes(&self) {
        #[cfg(any(test, feature = "counts"))]
        self.at
            .store(core::ptr::from_ref(Location::caller()).cast_mut(), Relaxed);
    }

    /// The caller begins to wait for it. Who has it then may be one that has just taken it, and is still said to be the one before.
    #[cfg_attr(any(test, feature = "counts"), track_caller)]
    #[inline(always)]
    pub fn waits(&self) -> Wait {
        Wait {
            #[cfg(any(test, feature = "counts"))]
            here: Location::caller(),
            #[cfg(any(test, feature = "counts"))]
            holder: near(self.at.load(Relaxed), Location::caller()),
            #[cfg(any(test, feature = "counts"))]
            since: crate::now(),
        }
    }
}

/// A place in the program, or null if it is said to be so far from another one that they can't be in one program: it was noted
/// before the program moved to where it is now. The monitor's first vCPU takes the heap's lock before that, and that is who the lock names
/// until the next one has it.
#[cfg(any(test, feature = "counts"))]
fn near(at: *mut Location<'static>, other: &'static Location<'static>) -> *mut Location<'static> {
    const FAR: usize = 1 << 31;
    let is_near = at.addr().abs_diff(core::ptr::from_ref(other).addr()) < FAR;
    if is_near { at } else { null_mut() }
}

impl Wait {
    /// It is over.
    #[inline(always)]
    pub fn ends(self) {
        #[cfg(any(test, feature = "counts"))]
        note(&self, crate::now().wrapping_sub(self.since));
    }
}

/// All waits of one place for another one.
#[cfg(any(test, feature = "counts"))]
struct Row {
    /// Whose it is, or 0.
    name: AtomicU64,
    here: AtomicPtr<Location<'static>>,
    holder: AtomicPtr<Location<'static>>,
    times: AtomicU64,
    cycles: AtomicU64,
    longest: AtomicU64,
}

/// More pairs than have been met: 1,024 rows were full in each counted start of macOS that had some use.
#[cfg(any(test, feature = "counts"))]
static ROWS: [Row; 1 << 12] = [const { Row::new() }; 1 << 12];

/// So many rows are looked at for a pair, as whoever notes a wait mostly has the lock by then: others wait for this.
#[cfg(any(test, feature = "counts"))]
const LOOKS: usize = 16;

#[cfg(any(test, feature = "counts"))]
impl Row {
    const fn new() -> Row {
        Row {
            name: AtomicU64::new(0),
            here: AtomicPtr::new(null_mut()),
            holder: AtomicPtr::new(null_mut()),
            times: AtomicU64::new(0),
            cycles: AtomicU64::new(0),
            longest: AtomicU64::new(0),
        }
    }

    fn is_for(&self, name: u64, wait: &Wait) -> bool {
        // Nearly always it is there, and then the row's line isn't taken from the other CPUs for this.
        let its = self.name.load(Relaxed);
        if its != 0 {
            return its == name;
        }
        match self.name.compare_exchange(0, name, Relaxed, Relaxed) {
            Ok(_) => {
                self.here
                    .store(core::ptr::from_ref(wait.here).cast_mut(), Relaxed);
                self.holder.store(wait.holder, Relaxed);
                true
            }
            Err(its) => its == name,
        }
    }
}

#[cfg(any(test, feature = "counts"))]
fn note(wait: &Wait, cycles: u64) {
    let row = row_for(&ROWS, wait);
    row.times.fetch_add(1, Relaxed);
    row.cycles.fetch_add(cycles, Relaxed);
    row.longest.fetch_max(cycles, Relaxed);
}

#[cfg(any(test, feature = "counts"))]
fn row_for<'a>(rows: &'a [Row], wait: &Wait) -> &'a Row {
    let here = core::ptr::from_ref(wait.here).addr();
    let name = crate::hash(&[here as u64, wait.holder.addr() as u64]) | 1;
    let last = rows.len() - 1;
    let first = name as usize % last;
    let mut some = rows[first..last].iter().chain(&rows[..first]).take(LOOKS);
    some.find(|row| row.is_for(name, wait))
        .unwrap_or(&rows[last])
}

/// What the waits of one place for another one came to, in cycles of the CPU's clock.
#[cfg(any(test, feature = "counts"))]
#[derive(Clone, Copy, Debug)]
pub struct Waited {
    /// Where the lock was asked for. `None`: these are the waits that found no row.
    pub here: Option<&'static Location<'static>>,
    /// Where he took it who had it as the wait began. Others may have had it after him.
    /// `None`: nobody had, or that was before the program moved.
    pub holder: Option<&'static Location<'static>>,
    pub times: u64,
    pub cycles: u64,
    pub longest: u64,
}

/// Each pair of places, in no order.
#[cfg(any(test, feature = "counts"))]
pub fn told() -> impl Iterator<Item = Waited> {
    let of = |at: &AtomicPtr<Location<'static>>| {
        // SAFETY: it is null or was made from a reference that lives for ever, and is where it was then, as `near` says.
        unsafe { at.load(Relaxed).as_ref() }
    };
    let rows = ROWS.iter().filter(|row| row.times.load(Relaxed) > 0);
    rows.map(move |row| Waited {
        here: of(&row.here),
        holder: of(&row.holder),
        times: row.times.load(Relaxed),
        cycles: row.cycles.load(Relaxed),
        longest: row.longest.load(Relaxed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_is_counted_for_the_place_that_waits_and_the_one_that_had_the_lock() {
        let lock = Holder::new();
        let its = |line: u32| {
            told().find(|its| {
                let here = its.here.filter(|here| here.file() == file!());
                here.is_some_and(|here| here.line() == line)
            })
        };
        lock.takes();
        let holder = line!() - 1;
        let mut waits = 0;
        let mut last = 0;
        for _ in 0..3 {
            let wait = lock.waits();
            last = line!() - 1;
            wait.ends();
            waits += 1;
        }
        let told = its(last).unwrap();
        assert_eq!((told.times, told.holder.unwrap().line()), (waits, holder));
        assert!(told.longest <= told.cycles);
        // Another one has it, and the same place waits for him: a row of its own.
        lock.takes();
        for n in 0..2 {
            if n == 1 {
                lock.takes();
            }
            lock.waits().ends();
        }
        let lines = holder..line!();
        let own = |its: &Waited| {
            let here = its.here.filter(|here| here.file() == file!());
            here.is_some_and(|here| lines.contains(&here.line()))
        };
        let times: u64 = super::told().filter(own).map(|its| its.times).sum();
        assert_eq!(times, 5);
    }

    /// Nothing is mapped there any more, so whoever reads the place's name faults.
    #[test]
    fn a_holder_from_before_the_program_moved_is_nobody() {
        let lock = Holder::new();
        let before = core::ptr::without_provenance_mut(0x4c_72f8);
        lock.at.store(before, Relaxed);
        lock.waits().ends();
        let line = line!() - 1;
        let is_its = |its: &Waited| its.here.is_some_and(|here| here.line() == line);
        let its = told().find(is_its).unwrap();
        assert!(its.holder.is_none(), "{its:?}");
        assert_eq!(its.times, 1);
    }

    /// A table that was full had each wait go through all of it, by whoever had the lock then.
    #[test]
    fn a_wait_that_finds_no_row_soon_goes_to_the_last_one() {
        let lock = Holder::new();
        let rows = [const { Row::new() }; 4 * LOOKS];
        let is_last = |row: &Row| core::ptr::eq(row, &rows[rows.len() - 1]);
        let wait = lock.waits();
        let first = row_for(&rows, &wait);
        assert!(!is_last(first));
        assert!(core::ptr::eq(row_for(&rows, &wait), first), "it has one");
        // All that are near are others' now, and most of the table is free.
        let name = first.name.load(Relaxed);
        let at = rows.iter().position(|row| core::ptr::eq(row, first));
        let near = (0..LOOKS).map(|n| (at.unwrap() + n) % (rows.len() - 1));
        near.for_each(|n| rows[n].name.store(name ^ 2, Relaxed));
        assert!(is_last(row_for(&rows, &wait)));
    }
}
