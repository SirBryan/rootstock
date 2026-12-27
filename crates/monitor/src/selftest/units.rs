//! Units written by hand, and a cache for them.
use alloc::boxed::Box;

use cache::{Cache, Found, Image, Key};
use unit::{Ctx, EntryPoint, FlagsAt, JMP, MapId, Reloc, Row, SpaceId, Stub, Unit};

use crate::lock::Once;
use crate::vcpus::El;
use crate::{code, log, start};

pub(super) const NOP: u8 = 0x90;
/// `mov eax, 7`
pub(super) const MOV_EAX_7: [u8; 5] = [0xb8, 7, 0, 0, 0];
/// `mov rax, [rdi]`
pub(super) const LOAD: [u8; 3] = [0x48, 0x8b, 0x07];
/// `mov [rdi], rax`
pub(super) const STORE: [u8; 3] = [0x48, 0x89, 0x07];

/// A unit's code, piece by piece.
#[derive(Default)]
pub(super) struct Bytes(pub(super) Unit);

impl Bytes {
    pub(super) fn of(bytes: &[u8]) -> Bytes {
        Bytes::default().then(bytes)
    }

    pub(super) fn then(mut self, bytes: &[u8]) -> Bytes {
        self.0.code.extend(bytes);
        self
    }

    pub(super) fn call(self, stub: Stub) -> Bytes {
        self.stub(0xe8, stub)
    }

    pub(super) fn jump(self, stub: Stub) -> Bytes {
        self.stub(JMP, stub)
    }

    fn stub(self, instruction: u8, id: Stub) -> Bytes {
        let mut this = self.then(&[instruction]);
        let at = this.0.code.len() as u32;
        this.0.relocs.push(Reloc::Stub { at, id });
        this.then(&[0; 4])
    }
}

/// The cache of the machine, for whichever test runs. The first vCPU makes it.
static CACHE: Once<Cache> = Once::new();

pub(super) fn make_cache() {
    // SAFETY: the one cache of a machine that runs one test.
    let Some([user, kernel]) = (unsafe { code::levels() }) else {
        log::crash(format_args!("no memory for the cache"))
    };
    let cpus = start::boot().cpus as usize;
    CACHE.set(Cache::new(user, kernel, cpus, [4096; 2]));
}

pub(super) fn cache() -> &'static Cache {
    CACHE.get()
}

/// Places `bytes` as the unit of the first word of `frame`, mapped at its own address in a space.
pub(super) fn place(space: SpaceId, el: El, frame: u64, bytes: Bytes) -> Found {
    let mut unit = Box::new(bytes.0);
    // The translator says it itself.
    if unit.entries.is_empty() {
        unit.entries.push(EntryPoint { word: 0, host: 0 });
        unit.used.push(0..1);
        unit.side.push(Row {
            host: 0,
            word: 0,
            len: 1,
            flags: FlagsAt::Saved,
            map: MapId::PLAN,
            commit: 0,
        });
    }
    let ctx = if el == El::El1 { Ctx::EL1 } else { Ctx(0) };
    let key = Key {
        frame,
        va_page: frame,
        ctx,
        space,
    };
    let since = cache().now();
    let Ok(unit) = Image::new(&unit, &[0]) else {
        log::crash(format_args!("the test's unit is none"));
    };
    let placed = cache().place(key, since, None, &unit, code::get());
    match (placed, cache().find(&key, 0, since)) {
        (Ok(_), Some(found)) => found,
        (error, _) => log::crash(format_args!("a unit was not placed: {error:?}")),
    }
}
