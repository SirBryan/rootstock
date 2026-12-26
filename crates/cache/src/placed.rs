//! What a vCPU needs to know of the unit that it leaves, readable without the cache's lock: every stub, fault and
//! interrupt asks for it.
//!
//! Whoever holds the lock writes it, before anything leads to the unit, and it never changes. It goes with the
//! unit's memory, once every vCPU has been quiet since the drop. So a vCPU that is in a unit finds it.

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use unit::{RegisterMap, Row};

use crate::chunks::CHUNK;
use crate::extents::GRAIN;
use crate::side::Side;
use crate::source::Source;
use crate::{Area, Key, NONE, Origin, UnitId, level};

pub(crate) struct Placed {
    pub(crate) key: Key,
    /// Offset in the area.
    pub(crate) at: u32,
    /// The bytes of the unit's own code.
    pub(crate) code_len: u32,
    pub(crate) side: Side,
    pub(crate) maps: Box<[RegisterMap]>,
    pub(crate) source: Source,
    /// Where its code has an ARM address, in 8 bytes that go with its page's. `None`: it can't be told.
    pub(crate) pcs: Option<Box<[u16]>>,
}

struct Slot {
    /// How many units the slot has had before, and how often they fell asleep.
    generation: AtomicU32,
    unit: UnsafeCell<Option<Placed>>,
}

/// Values in chunks that are made as they are needed, and never move.
struct Chunked<T> {
    chunks: Box<[AtomicPtr<T>]>,
    value: fn() -> T,
    its: PhantomData<Box<[T]>>,
}

impl<T> Chunked<T> {
    const EACH: usize = CHUNK / size_of::<T>();

    /// Of up to `most` values, each `value()` at first.
    fn new(most: usize, value: fn() -> T) -> Chunked<T> {
        let chunks = (0..most.div_ceil(Self::EACH)).map(|_| AtomicPtr::new(ptr::null_mut()));
        Chunked {
            chunks: chunks.collect(),
            value,
            its: PhantomData,
        }
    }

    fn get(&self, index: u32) -> Option<&T> {
        let chunk = self.chunks.get(index as usize / Self::EACH)?;
        let chunk = chunk.load(Ordering::Acquire);
        if chunk.is_null() {
            return None;
        }
        // SAFETY: a chunk has `EACH` values.
        let value = unsafe { chunk.add(index as usize % Self::EACH) };
        // SAFETY: `make` made it of a box, which stays for as long as `self`, and lends it to nobody mutably.
        Some(unsafe { &*value })
    }

    /// Makes the chunk with `index`, if there is none and there may be one. Returns the bytes that took. One
    /// caller at a time.
    fn make(&self, index: u32) -> usize {
        let Some(chunk) = self.chunks.get(index as usize / Self::EACH) else {
            return 0;
        };
        if !chunk.load(Ordering::Relaxed).is_null() {
            return 0;
        }
        let values: Box<[T]> = (0..Self::EACH).map(|_| (self.value)()).collect();
        chunk.store(Box::into_raw(values).cast(), Ordering::Release);
        CHUNK
    }
}

impl<T> Drop for Chunked<T> {
    fn drop(&mut self) {
        for chunk in &mut self.chunks {
            let chunk = *chunk.get_mut();
            if !chunk.is_null() {
                let values = ptr::slice_from_raw_parts_mut(chunk, Self::EACH);
                // SAFETY: `make` got it from a box of as many values, and nobody else frees it.
                drop(unsafe { Box::from_raw(values) });
            }
        }
    }
}

struct Shared {
    slots: Chunked<Slot>,
    /// The code areas of EL0 and EL1.
    areas: [Grains; 2],
}

// SAFETY: a `Slot` is the one part that a thread may not share. Only the one `Units` writes its unit, and
// `Units::take` and `Left::origin` say why nobody reads it then.
unsafe impl Sync for Shared {}
// SAFETY: nothing in it has a tie to a thread.
unsafe impl Send for Shared {}

struct Grains {
    run: u64,
    len: u32,
    /// The slot of the unit that last had each [`GRAIN`]. It may be gone.
    slots: Chunked<AtomicU32>,
}

impl Grains {
    fn new(area: &Area) -> Grains {
        Grains {
            run: area.start(),
            len: area.len(),
            slots: Chunked::new((area.len() / GRAIN) as usize, || AtomicU32::new(NONE)),
        }
    }
}

impl Shared {
    fn slot(&self, slot: u32) -> Option<&Slot> {
        self.slots.get(slot)
    }

    /// The slot of the unit whose code `host` is in, and where that is in the unit.
    ///
    /// # Safety
    ///
    /// As for [`Left::origin`].
    unsafe fn at(&self, host: u64) -> Option<(u32, &Placed, u32)> {
        self.areas.iter().find_map(|area| {
            let offset = u32::try_from(host.checked_sub(area.run)?).ok()?;
            if offset >= area.len {
                return None;
            }
            let slot = area.slots.get(offset / GRAIN)?.load(Ordering::Acquire);
            let unit = self.slot(slot)?.unit.get();
            // SAFETY: by the caller's word nobody writes it before the reference is gone.
            let unit = unsafe { &*unit }.as_ref()?;
            let inside = offset.checked_sub(unit.at)?;
            (inside < unit.code_len).then_some((slot, unit, inside))
        })
    }

    fn origin(&self, slot: u32, unit: &Placed, row: Row) -> Option<Origin> {
        let map = row.map.index().and_then(|index| unit.maps.get(index));
        Some(Origin {
            unit: UnitId {
                slot,
                generation: self.slot(slot)?.generation.load(Ordering::Relaxed),
            },
            key: unit.key,
            row,
            start: self.areas[level(unit.key.ctx)].run + u64::from(unit.at + row.host),
            map: map.cloned(),
            pc: unit.key.pc(row.word),
            instruction: unit.source.word(row.word),
        })
    }
}

/// The slots, for whoever holds the cache's lock.
pub(crate) struct Units {
    shared: Arc<Shared>,
    bytes: usize,
}

impl Units {
    pub(crate) fn new(areas: [&Area; 2]) -> Units {
        // Each unit has a grain of its own. Slots that are left out for good are more than rare.
        let most = areas.map(|area| (area.len() / GRAIN) as usize).iter().sum();
        let empty = || Slot {
            generation: AtomicU32::new(0),
            unit: UnsafeCell::new(None),
        };
        Units {
            shared: Arc::new(Shared {
                slots: Chunked::new(most, empty),
                areas: areas.map(Grains::new),
            }),
            bytes: 0,
        }
    }

    /// The same, for vCPUs that are in units.
    pub(crate) fn left(&self) -> Left {
        Left(self.shared.clone())
    }

    /// The bytes of the slots, which only grow.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether there is, or now is, a slot of this number.
    pub(crate) fn make(&mut self, slot: u32) -> bool {
        self.bytes += self.shared.slots.make(slot);
        self.shared.slot(slot).is_some()
    }

    pub(crate) fn get(&self, slot: u32) -> Option<&Placed> {
        let unit = self.shared.slot(slot)?.unit.get();
        // SAFETY: this is the only `Units`, and writing takes it mutably.
        unsafe { &*unit }.as_ref()
    }

    /// The unit in a slot known to be taken.
    pub(crate) fn of(&self, slot: u32) -> &Placed {
        match self.get(slot) {
            Some(unit) => unit,
            None => unreachable!("a slot in use has no unit"),
        }
    }

    /// Puts a unit of `len` bytes, with its stubs, into a slot that has none.
    pub(crate) fn put(&mut self, slot: u32, len: u32, unit: Placed) {
        assert!(self.get(slot).is_none(), "a slot has two units");
        let area = &self.shared.areas[level(unit.key.ctx)];
        let grains = unit.at / GRAIN..(unit.at + len).div_ceil(GRAIN);
        if let Some(slot) = self.shared.slot(slot) {
            // SAFETY: this is the only `Units`, and it is borrowed mutably. No vCPU is in the unit yet, so none
            // reads it.
            unsafe { *slot.unit.get() = Some(unit) };
        }
        for grain in grains {
            self.bytes += area.slots.make(grain);
            if let Some(its) = area.slots.get(grain) {
                its.store(slot, Ordering::Release);
            }
        }
    }

    /// Notes that a grain outside of a slot's unit goes with it: whoever asks for an address there finds no other's unit,
    /// which might be written meanwhile.
    pub(crate) fn lend(&mut self, level: usize, at: u32, slot: u32) {
        let area = &self.shared.areas[level];
        self.bytes += area.slots.make(at / GRAIN);
        if let Some(its) = area.slots.get(at / GRAIN) {
            its.store(slot, Ordering::Release);
        }
    }

    /// Takes a unit out, that no vCPU is in any more.
    pub(crate) fn take(&mut self, slot: u32) -> Option<Placed> {
        let unit = self.shared.slot(slot)?.unit.get();
        // SAFETY: this is the only `Units`, and it is borrowed mutably. Whoever reads by a `Left` has said that
        // this is not called meanwhile.
        unsafe { (*unit).take() }
    }

    /// Makes a unit another key's, that no vCPU is in.
    pub(crate) fn give(&mut self, slot: u32, key: Key) {
        let Some(slot) = self.shared.slot(slot) else {
            return;
        };
        // SAFETY: this is the only `Units`, and it is borrowed mutably. No vCPU is in the unit, so none reads it.
        if let Some(unit) = unsafe { &mut *slot.unit.get() } {
            unit.key = key;
        }
    }

    pub(crate) fn generation(&self, slot: u32) -> u32 {
        let slot = self.shared.slot(slot);
        slot.map_or(0, |slot| slot.generation.load(Ordering::Relaxed))
    }

    /// Lets no [`UnitId`] from before name the slot's unit. False if it has gone round.
    pub(crate) fn renew(&mut self, slot: u32) -> bool {
        let next = self.generation(slot).checked_add(1);
        if let (Some(next), Some(slot)) = (next, self.shared.slot(slot)) {
            slot.generation.store(next, Ordering::Relaxed);
        }
        next.is_some()
    }

    /// The unit and the row that a host address is in.
    pub(crate) fn find_host(&self, host: u64) -> Option<(UnitId, Row)> {
        // SAFETY: only this `Units` takes units out, and it is borrowed.
        let (slot, unit, inside) = unsafe { self.shared.at(host) }?;
        let id = UnitId {
            slot,
            generation: self.generation(slot),
        };
        Some((id, unit.side.locate(inside)?))
    }
}

/// The units, for a vCPU that is in one.
pub(crate) struct Left(Arc<Shared>);

impl Left {
    /// What the code at a host address was made from. `None` if that is in no unit's own code.
    ///
    /// # Safety
    ///
    /// If `host` is in a code area, it is in a unit whose memory nobody frees before this returns.
    pub(crate) unsafe fn origin(&self, host: u64) -> Option<Origin> {
        // SAFETY: the caller's word.
        let (slot, unit, inside) = unsafe { self.0.at(host) }?;
        self.0.origin(slot, unit, unit.side.locate(inside)?)
    }

    /// The row behind that of `origin`.
    ///
    /// # Safety
    ///
    /// As for [`Left::origin`] and the address of `origin`.
    pub(crate) unsafe fn behind(&self, origin: &Origin) -> Option<Origin> {
        // SAFETY: the caller's word.
        let (slot, unit, inside) = unsafe { self.0.at(origin.start) }?;
        self.0.origin(slot, unit, unit.side.behind(inside)?)
    }
}
