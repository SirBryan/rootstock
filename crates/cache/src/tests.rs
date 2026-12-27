//! One vCPU's view: what each call does, in the order a runtime makes them.
extern crate std;

use alloc::vec;
use alloc::vec::Vec;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};

use unit::{Exit, FlagsAt, Home, JMP, Malformed, MapId, RegisterMap, Reloc, Unit};

use super::*;
use crate::area::load_16;

/// Memory for an area, written and read at the same address.
pub(crate) fn area(len: usize) -> Area {
    #[repr(C, align(64))]
    #[derive(Clone)]
    struct Line([u8; 64]);
    let memory = Vec::leak(vec![Line([0; 64]); len / 64]);
    let write = NonNull::from(&mut *memory).cast::<u8>();
    // SAFETY: leaked, so it lives for ever, and nothing else has it.
    unsafe { Area::new(write, write.as_ptr() as u64, len) }.unwrap()
}

/// Every stub and function at one address in reach of the areas.
pub(crate) struct At(pub(crate) u64);

/// The flag of part 0.
pub(crate) const FLAGS: u32 = 0x1000;

impl Addresses for At {
    fn gates(&self) -> Option<Gates> {
        Some(Gates {
            flags: FLAGS,
            walk: self.0,
            lookup: self.0 + 0x100,
        })
    }
    fn stub(&self, _: Stub, _: Ctx) -> Option<u64> {
        Some(self.0)
    }
    fn known(&self, id: u32, _: Ctx) -> Option<u64> {
        (id == 0).then_some(self.0)
    }
}

fn read<const N: usize>(host: u64) -> [u8; N] {
    // SAFETY: the tests read only what they placed, from one thread.
    unsafe { (host as *const [u8; N]).read() }
}

/// Where the jump at `host` goes.
fn jump(host: u64) -> u64 {
    assert_eq!(read::<1>(host), [JMP]);
    let distance = i32::from_le_bytes(read(host + 1));
    (host + 5).wrapping_add_signed(distance.into())
}

fn lookup(table: Table, pc: u64) -> Entry {
    let at = (table.at + (pc << 2 & table.mask)) as *mut Entry;
    // SAFETY: inside the table by its mask.
    unsafe { load_16(NonNull::new(at).unwrap()) }
}

pub(crate) fn only(space: u32) -> RangeInclusive<SpaceId> {
    SpaceId(space)..=SpaceId(space)
}

/// Whether translated code that looks for `pc` goes on by itself.
fn hits(table: Table, pc: u64) -> bool {
    lookup(table, pc).pc == pc
}

const CODE: usize = 4096;
const EL1: Ctx = Ctx::EL1;
const EL0: Ctx = Ctx(0);
const WORDS: [u32; 4096] = [7; 4096];

/// What [`Cache::drop_changed`] reads where nothing has changed.
fn same(_: &Key, _: u32, to: &mut [u32]) -> bool {
    to.copy_from_slice(&WORDS[..to.len()]);
    true
}

pub(crate) struct Bench {
    pub(crate) cache: Cache,
    pub(crate) at: At,
}

fn bench() -> Bench {
    bench_of(CODE)
}

/// With `code` bytes for EL0's units.
pub(crate) fn bench_of(code: usize) -> Bench {
    let user = Level {
        code: area(code),
        tables: area(4096),
    };
    let kernel = Level {
        code: area(CODE),
        tables: area(4096),
    };
    let at = At(user.code.run(0));
    Bench {
        // One that runs, and two whose tables stay in use while it does.
        cache: Cache::new(user, kernel, 3, [16; 2]),
        at,
    }
}

/// Two words, `word` and the next, that jump `target` bytes from the page's start.
fn image(unit: &Unit) -> Image {
    Image::new(unit, &WORDS).unwrap()
}

fn images(units: &[Unit]) -> Vec<Image> {
    units.iter().map(image).collect()
}

fn piece(word: u32, target: i64) -> Unit {
    let row = Row {
        host: 0,
        word,
        len: 1,
        flags: FlagsAt::Saved,
        map: MapId::PLAN,
        commit: 0,
    };
    Unit {
        code: vec![0x90, 0x90, 0x90, JMP, 0, 0, 0, 0],
        used: core::iter::once(word..word + 2).collect(),
        entries: vec![EntryPoint { word, host: 0 }],
        side: vec![
            row,
            Row {
                host: 3,
                word: word + 1,
                ..row
            },
        ],
        exits: vec![Exit {
            host: 3,
            target,
            in_rax: false,
        }],
        ..Unit::default()
    }
}

fn key(frame: u64, va_page: u64, space: u32) -> Key {
    Key {
        frame,
        va_page,
        ctx: EL0,
        space: SpaceId(space),
    }
}

impl Bench {
    /// What a walk begun now finds.
    fn find(&self, key: &Key, word: u32) -> Option<Found> {
        self.cache.find(key, word, self.cache.now())
    }

    /// As if the digest had come with the page's last unit.
    fn set_digest(&self, key: &Key, digest: PageDigest) {
        self.cache.inner.lock().pages.get_mut(key).unwrap().digest = Some(digest);
    }

    /// The bytes of a frame change, and someone comes there who sees that.
    fn change(&self, frame: u64) {
        self.cache.drop_frame(frame);
        self.cache.compare(frame, self.cache.now(), &[]);
    }

    fn place(&self, key: Key, unit: &Unit) -> Result<Found, PlaceError> {
        self.cache
            .place(key, self.cache.now(), None, &image(unit), &self.at)?;
        Ok(self.find(&key, unit.entries[0].word).unwrap())
    }

    fn origin(&self, host: u64) -> Option<Origin> {
        // SAFETY: no other thread frees units meanwhile, or this one is vCPU 0 and is in the unit.
        unsafe { self.cache.origin(host) }
    }

    /// For a vCPU whose tables lead to its region's.
    fn follow(&self, exit: ExitId) -> Option<(u64, Option<Found>)> {
        // SAFETY: as in `origin`.
        unsafe { self.cache.follow(exit, |_| true) }
    }

    fn follow_in(&self, tables: [Table; 2], pc: u64) -> Option<Found> {
        // SAFETY: as in `origin`.
        unsafe { self.cache.follow_in(tables, pc, |_| true) }
    }

    /// The exit whose stub the unit's jump goes to.
    fn asked(&self, found: Found) -> ExitId {
        let stub = jump(found.host + 3);
        assert_eq!(read::<1>(stub), [0xb8]);
        assert_eq!(jump(stub + 5), self.at.0);
        ExitId(u32::from_le_bytes(read(stub + 1)))
    }
}

const A: u64 = 0x10000;
const B: u64 = 0x20000;

#[test]
fn a_unit_is_found_by_the_words_it_can_be_entered_at() {
    let b = bench();
    let found = b.place(key(1, A, 5), &piece(4, 0)).unwrap();
    assert_eq!(found.pc, A + 16);
    assert_eq!(b.find(&key(1, A, 5), 5), None);
    for other in [
        key(2, A, 5),
        key(1, B, 5),
        key(1, A, 6),
        Key {
            ctx: EL1,
            ..key(1, A, 5)
        },
    ] {
        assert_eq!(b.find(&other, 4), None);
    }
}

#[test]
fn relocations_get_the_address_the_unit_is_at() {
    let b = bench();
    let mut unit = piece(0, 0);
    unit.code.extend([0; 16]);
    unit.relocs = vec![
        Reloc::GuestPc { at: 8, add: -4 },
        Reloc::Stub {
            at: 16,
            id: Stub::Svc,
        },
        Reloc::Known { at: 20, id: 0 },
    ];
    b.place(key(9, B, 5), &piece(0, 0)).unwrap();
    let host = b.place(key(1, A, 5), &unit).unwrap().host;
    assert_eq!(u64::from_le_bytes(read(host + 8)), A - 4);
    for at in [16, 20] {
        let distance = i32::from_le_bytes(read(host + at));
        assert_eq!((host + at + 4).wrapping_add_signed(distance.into()), b.at.0);
    }
    unit.relocs[2] = Reloc::Known { at: 20, id: 1 };
    assert_eq!(b.place(key(1, B, 5), &unit), Err(PlaceError::OutOfReach));
    let far = At(b.at.0 ^ 1 << 40);
    let placed = b.cache.place(
        key(1, B, 5),
        b.cache.now(),
        None,
        &image(&piece(0, 0)),
        &far,
    );
    assert_eq!(placed, Err(PlaceError::OutOfReach));
}

#[test]
fn a_link_is_cut_when_its_target_goes() {
    let b = bench();
    let from = b.place(key(1, A, 5), &piece(0, (B - A) as i64)).unwrap();
    let to = b.place(key(2, B, 5), &piece(0, 0)).unwrap();
    let exit = b.asked(from);
    assert_eq!(b.follow(exit).unwrap().0, B);
    assert!(b.cache.link(exit, to));
    assert_eq!(jump(from.host + 3), to.host);
    b.change(2);
    assert_eq!(b.asked(from), exit);
    assert!(!b.cache.link(exit, to));
}

#[test]
fn units_that_nobody_asked_for_are_placed_with_the_first_and_linked_to_one_another() {
    let b = bench();
    let (page, elsewhere) = (key(1, A, 5), key(2, B, 5));
    let more = |key, since, units: &[Unit]| b.cache.place_more(key, since, &images(units), &b.at);
    let since = b.cache.now();
    assert!(b.cache.is_new(&page));
    let first = b.place(page, &piece(0, 16)).unwrap();
    assert!(!b.cache.is_new(&page));
    let mut both = piece(8, 0);
    both.entries.push(EntryPoint { word: 9, host: 3 });
    let units = [
        piece(4, (B - A) as i64),
        // There is one for its entry.
        piece(0, 0),
        both,
        piece(9, 0),
        // To a word that has no unit.
        piece(6, 60),
    ];
    assert!(more(page, since, &units));
    b.cache.link_page(&page);
    let [second, third, last] = [4, 8, 6].map(|word| b.find(&page, word).unwrap());
    assert_eq!(b.cache.tally().units, 4);
    assert_eq!(jump(first.host + 3), second.host);
    assert_eq!(jump(third.host + 3), first.host);
    assert_eq!(b.follow(b.asked(second)).unwrap().0, B);
    b.asked(last);

    // It gets no more once it has changed, fell asleep or went, and one that is not there gets none.
    assert!(!more(elsewhere, since, &units));
    b.cache.drop_mapping(Some(only(5)), A..=A);
    assert!(!more(page, b.cache.now(), &units));
    b.cache.link_page(&page);
    b.find(&page, 0).unwrap();
    assert!(!more(page, since, &units), "a walk from before");
    assert!(more(page, b.cache.now(), &units));
    b.change(1);
    assert!(!more(page, b.cache.now(), &units));
}

#[test]
fn a_page_is_linked_to_what_a_walk_would_find_and_to_nothing_else() {
    let shared = SpaceId::region(1);
    let own = SpaceId::own(1, 1).within(1);
    assert_eq!(own.shared(), shared);
    let of = |frame, va_page, space| Key {
        space,
        ..key(frame, va_page, 0)
    };
    let to_b = |word: i64| (B - A) as i64 + word * 4;
    // What is at B: of the space itself, of what it shares, of another, of another context, asleep, changed.
    for case in 0..6 {
        let b = bench();
        let other = SpaceId::own(1, 2).within(1);
        let space = [own, shared, other, own, own, own][case];
        let mut target = of(2, B, space);
        if case == 3 {
            target.ctx = Ctx(target.ctx.0 | Ctx::TBI.0);
        }
        let to = b.place(target, &piece(4, 0)).unwrap();
        match case {
            4 => drop(b.cache.drop_mapping(None, B..=B)),
            5 => drop(b.cache.drop_frame(2)),
            _ => {}
        }
        let page = of(1, A, own);
        let from = b.place(page, &piece(0, to_b(4))).unwrap();
        let beside = b.place(page, &piece(2, to_b(5))).unwrap();
        b.cache.link_page(&page);
        b.asked(beside);
        match case {
            0 => {
                assert_eq!(jump(from.host + 3), to.host);
                b.cache.drop_mapping(Some(own..=own), B..=B);
                b.asked(from);
            }
            // By a gate, which asks whether the space has the region's code there.
            1 => assert_eq!(behind(&b, jump(from.host + 3)).0, to.host),
            _ => drop(b.asked(from)),
        }
    }
}

#[test]
fn units_that_nobody_asked_for_take_no_room_that_others_will_need() {
    let b = bench();
    let page = key(1, A, 5);
    b.place(page, &piece(0, 0)).unwrap();
    let units: Vec<Unit> = (1..100).map(|n| piece(n * 2, 0)).collect();
    assert!(
        !b.cache
            .place_more(page, b.cache.now(), &images(&units), &b.at)
    );
    let Tally {
        units,
        code,
        gone_for_code,
        ..
    } = b.cache.tally();
    assert_eq!(
        (code[0], units, gone_for_code),
        (CODE as u64 / 4 * 3, 48, 0)
    );
}

#[test]
fn a_page_whose_address_was_dropped_is_reached_only_by_a_new_walk() {
    type Act = fn(&Cache) -> Moment;
    let cases: [Act; 3] = [
        |c| c.drop_mapping(Some(only(5)), B..=B),
        |c| c.drop_mapping(None, B..=B),
        |c| c.drop_spaces(only(5)),
    ];
    for (case, act) in cases.into_iter().enumerate() {
        let b = bench();
        b.cache.quiet(0);
        let table = b.cache.table(0, SpaceId(5), EL0).unwrap();
        // One of another page goes to the first word of this one, whose units go to each other.
        let far = piece(0, B.wrapping_sub(A).cast_signed());
        let from = b.place(key(1, A, 5), &far).unwrap();
        let to = b.place(key(2, B, 5), &piece(0, 8)).unwrap();
        let near = b.place(key(2, B, 5), &piece(2, 0)).unwrap();
        for (exit, to) in [(from, to), (to, near), (near, to)] {
            assert!(b.cache.link(b.asked(exit), to));
        }
        assert!(b.cache.enter(table, to));

        let first = b.cache.now();
        let moment = act(&b.cache);
        assert!(!b.cache.passed(moment), "case {case}: vCPU 0 may be in it");
        let between = b.cache.now();
        let same = act(&b.cache) == moment;
        assert!(same, "case {case}: nothing new to wait for");
        let of_it = |inner: &Inner| {
            inner
                .places
                .by_space
                .iter()
                .filter(|page| page.2 == 2)
                .count()
        };
        assert_eq!(
            of_it(&b.cache.inner.lock()),
            0,
            "case {case}: a drop passes it by"
        );
        assert_eq!(b.cache.look_up(table, to.pc), None, "case {case}");
        let exit = b.asked(from);
        assert_eq!(jump(to.host + 3), near.host, "case {case}: of one page");

        for since in [first, between] {
            assert_eq!(b.cache.find(&key(2, B, 5), 0, since), None, "case {case}");
        }
        assert!(!b.cache.enter(table, to) && !b.cache.link(exit, to));
        let again = b.find(&key(2, B, 5), 0).unwrap();
        assert_eq!((again.host, again.pc), (to.host, to.pc), "case {case}");
        assert!(!b.cache.enter(table, to), "case {case}: found before");
        let table = b.cache.table(0, SpaceId(5), EL0).unwrap();
        assert!(b.cache.enter(table, again) && b.cache.link(b.asked(from), again));
        assert!(b.cache.find(&key(2, B, 5), 0, first).is_some());

        let next = act(&b.cache);
        assert!(next > moment, "case {case}: it was reached again");
        b.asked(from);
        b.cache.quiet(0);
        assert!(b.cache.passed(next));
        b.change(2);
        assert_eq!(b.find(&key(2, B, 5), 0), None, "case {case}");
    }
}

#[test]
fn units_asleep_go_to_another_space_that_has_the_frame_once_nobody_is_in_them() {
    let pc_of = |found: Found| u64::from_le_bytes(read(found.host + 8));
    let with_pc = |word: u32| {
        let mut unit = piece(word, 8);
        unit.code.extend([0; 8]);
        unit.relocs = vec![Reloc::GuestPc { at: 8, add: 4 }];
        unit
    };
    // At the same address, and at another. The program has ended, or has the page it leads to still.
    for (to, ended) in [(B, true), (B, false), (A, true), (A, false)] {
        let b = bench();
        b.cache.quiet(0);
        // One page, of a frame that has another one elsewhere that is in use.
        let first = b.place(key(2, B, 5), &with_pc(0)).unwrap();
        let second = b.place(key(2, B, 5), &with_pc(2)).unwrap();
        let far = b.place(key(1, A, 5), &piece(0, 0)).unwrap();
        let leaves = b
            .place(key(2, B, 5), &piece(4, A.wrapping_sub(B).cast_signed()))
            .unwrap();
        let shared = Key {
            space: SpaceId::GLOBAL,
            ..key(4, 4 * A, 0)
        };
        let shared = b.place(shared, &piece(0, 0)).unwrap();
        let calls = b
            .place(key(2, B, 5), &piece(8, 4 * A as i64 - B as i64))
            .unwrap();
        for (exit, to) in [
            (first, second),
            (second, second),
            (leaves, far),
            (calls, shared),
        ] {
            assert!(b.cache.link(b.asked(exit), to));
        }
        let used = b.place(key(2, B, 6), &with_pc(6)).unwrap();
        let table = b.cache.table(0, SpaceId(5), EL0).unwrap();
        assert!(b.cache.enter(table, first));

        let new = key(2, to, 7);
        assert_eq!(b.find(&new, 0), None, "in use");
        let before = b.cache.now();
        let moment = if ended {
            b.cache.drop_spaces(only(5))
        } else {
            b.cache.drop_mapping(Some(only(5)), B..=B)
        };
        assert_eq!(b.find(&new, 0), None, "vCPU 0 may be in it");
        b.cache.quiet(0);
        assert!(b.cache.passed(moment));
        // What it is not for.
        b.cache.drop_mapping(Some(only(7)), to..=to);
        assert_eq!(b.cache.find(&new, 0, before), None, "an old walk");
        for other in [
            Key { ctx: EL1, ..new },
            Key {
                space: SpaceId::GLOBAL,
                ..new
            },
            Key {
                space: SpaceId::region(1),
                ..new
            },
            Key {
                space: SpaceId::FLAT,
                ..new
            },
            Key { frame: 3, ..new },
        ] {
            assert_eq!(b.find(&other, 0), None, "{other:?}");
        }

        let found = b.find(&new, 0).unwrap();
        assert_eq!((found.host, found.pc), (first.host, to));
        assert_eq!(pc_of(found), to + 4, "its own address");
        assert_eq!(jump(found.host + 3), second.host, "of one page");
        assert_eq!(b.origin(found.host).unwrap().key, new);
        let found = b.find(&new, 4).unwrap();
        let exit = b.asked(found);
        let leads_to = to.wrapping_add(A).wrapping_sub(B);
        assert_eq!(b.follow(exit), Some((leads_to, None)));
        // From another address the same distance leads elsewhere.
        let calls = b.find(&new, 8).unwrap();
        if to == B {
            assert_eq!(jump(calls.host + 3), shared.host);
        } else {
            b.asked(calls);
        }
        let tally = b.cache.tally();
        assert_eq!((tally.taken_over, tally.asleep), (1, ended.into()));
        // The space it was of has nothing of it left, by its table or by a walk, nor from before.
        assert_eq!(b.find(&key(2, B, 5), 0), None);
        assert_eq!(b.cache.look_up(table, B), None);
        assert!(!b.cache.enter(table, first) && b.cache.key(first.unit).is_none());
        assert_eq!((pc_of(used), b.find(&key(2, B, 6), 6)), (B + 4, Some(used)));

        // It is the new space's as if it had been made there.
        let own = b.place(key(1, A, 7), &piece(0, to.wrapping_sub(A).cast_signed()));
        let own = own.unwrap();
        assert!(b.cache.link(b.asked(own), b.find(&new, 0).unwrap()));
        b.cache.drop_mapping(Some(only(7)), to..=to);
        b.asked(own);
        b.cache.quiet(0);
        // Asleep again, it goes back, and makes room as any page does.
        let back = b.find(&key(2, B, 5), 0).unwrap();
        assert_eq!((back.host, pc_of(back)), (first.host, B + 4));
        b.cache.drop_spaces(only(5));
        for _ in 0..64 {
            b.cache.make_room(EL0);
            b.cache.quiet(0);
        }
        assert_eq!(b.cache.tally().pages, 0);
        assert_eq!(b.find(&new, 0), None);
    }
}

/// The walk was too old, so the page changes hands and stays asleep.
#[test]
fn a_page_that_was_taken_over_for_nothing_makes_room() {
    let b = bench();
    b.place(key(2, B, 5), &piece(0, 0)).unwrap();
    b.cache.drop_spaces(only(5));
    let since = b.cache.now();
    b.cache.drop_spaces(only(6));
    assert_eq!(b.cache.find(&key(2, B, 6), 0, since), None);
    assert!(b.cache.tally().taken_over == 1 && b.cache.tally().asleep == 1);
    b.cache.make_room(EL0);
    assert_eq!(b.cache.tally().pages, 0);
}

#[test]
fn what_programs_share_goes_to_no_space_by_itself() {
    for shared in [SpaceId::GLOBAL, SpaceId::region(1), SpaceId::FLAT] {
        let b = bench();
        let of = Key {
            space: shared,
            ..key(2, B, 0)
        };
        b.place(of, &piece(0, 0)).unwrap();
        b.cache.drop_spaces(shared..=shared);
        assert!(b.cache.tally().asleep == 1);
        assert_eq!(b.find(&key(2, B, 5), 0), None, "{shared:?}");
    }
}

#[test]
fn a_large_unit_with_its_address_far_inside_moves_too() {
    let b = bench_of(1 << 18);
    let mut unit = piece(0, 0);
    unit.code.resize((1 << 16) + 8, 0x90);
    unit.relocs = vec![Reloc::GuestPc {
        at: 1 << 16,
        add: 0,
    }];
    b.place(key(2, B, 5), &unit).unwrap();
    b.cache.drop_spaces(only(5));
    let moved = b.find(&key(2, A, 6), 0).unwrap();
    // SAFETY: it is in the unit.
    let its = unsafe { ((moved.host + (1 << 16)) as *const u64).read_unaligned() };
    assert_eq!(its, A);
}

#[test]
fn a_look_leaves_the_pages_that_are_still_there_as_they_are() {
    let b = bench();
    b.cache.quiet(0);
    let table = b.cache.table(0, SpaceId(5), EL0).unwrap();
    let before = b.cache.now();
    let to = |va: u64| piece(0, va.wrapping_sub(A).cast_signed());
    let from = b.place(key(1, A, 5), &to(B)).unwrap();
    let stays = b.place(key(2, B, 5), &piece(0, 0)).unwrap();
    // Not at a page's first word, as it would take the other's place in the lookup table.
    let gone = B + PAGE + 20;
    let moved = b.place(key(3, B + PAGE, 5), &piece(5, 0)).unwrap();
    let other = b.place(key(4, B, 6), &piece(0, 0)).unwrap();
    assert!(b.cache.link(b.asked(from), stays));
    assert!([stays, moved].map(|unit| b.cache.enter(table, unit)) == [true; 2]);
    let at_hand = [B, gone].map(|pc| b.cache.look_up(table, pc));
    assert_eq!(at_hand, [Some(stays.host), Some(moved.host)]);

    let mut seen = Vec::new();
    b.cache.look_over(&only(5), |key| {
        seen.push((key.va_page, key.frame));
        (key.frame != 3).then_some(false)
    });
    assert_eq!(
        seen,
        [(A, 1), (B, 2), (B + PAGE, 3)],
        "in order, of its own"
    );
    assert_eq!(jump(from.host + 3), stays.host);
    assert_eq!(b.cache.look_up(table, B), Some(stays.host));
    assert_eq!(b.cache.look_up(table, gone), None);
    // Whoever walked before may have seen what is no more. What stays is as good for an old walk as for a new one.
    assert_eq!(b.cache.find(&key(3, B + PAGE, 5), 5, before), None);
    for (key, found) in [(key(2, B, 5), stays), (key(4, B, 6), other)] {
        assert_eq!(b.cache.find(&key, 0, before), Some(found));
    }
    let again = b.find(&key(3, B + PAGE, 5), 5).unwrap();
    assert_eq!(again.host, moved.host, "it only sleeps");
    b.cache.look_over(&only(5), |_| Some(false));
    assert!(!b.cache.enter(table, moved) && b.cache.enter(table, stays));
}

/// A `TLBI` for an address and one ASID is for a global mapping there too, whatever the ASID.
#[test]
fn a_drop_for_another_program_is_for_what_a_walk_found_mapped_for_all() {
    let b = bench();
    let (all, of_5) = (key(1, A, 5), key(2, B, 5));
    let walk = |since, for_all| Walk { since, for_all };
    let are_awake = || [all, of_5].map(|key| !b.cache.inner.lock().pages[&key].asleep);
    let drop_for = |asid| b.cache.drop_mapping(Some(only(asid)), A..=B);

    b.cache.quiet(0);
    b.place(of_5, &piece(0, 0)).unwrap();
    let (unit, now) = (piece(0, 0), b.cache.now());
    let placed = b
        .cache
        .place(all, walk(now, true), None, &image(&unit), &b.at);
    placed.unwrap();
    let moment = drop_for(6);
    assert_eq!(are_awake(), [false, true]);
    assert_eq!(b.cache.find(&all, 0, walk(now, true)), None);
    assert!(!b.cache.passed(moment), "a vCPU may be in it");
    assert_eq!(drop_for(7), moment);
    b.cache.quiet(0);

    // Found by a mapping of its own space, then by one for all: that walk may have been before the drop, which passed the
    // page by.
    let before = b.cache.now();
    assert!(b.cache.find(&all, 0, before).is_some());
    drop_for(6);
    assert_eq!(are_awake(), [true; 2]);
    assert_eq!(b.cache.find(&all, 0, walk(before, true)), None);
    let now = b.cache.now();
    assert!(b.cache.find(&all, 0, walk(now, true)).is_some());
    assert!(b.cache.find(&all, 0, now).is_some(), "it stays noted");
    drop_for(6);
    assert_eq!(are_awake(), [false, true]);

    // A vCPU that looks where its tables lead now walks as well.
    assert!(b.find(&all, 0).is_some());
    b.cache
        .look_over(&only(5), |key| Some(key.va_page == all.va_page));
    drop_for(6);
    assert_eq!(are_awake(), [false, true]);
}

#[test]
fn an_exit_is_linked_without_a_walk_to_code_that_somebody_walked_to_and_nobody_dropped_since() {
    let own = SpaceId::own(7, 0).within(1);
    let shared = SpaceId::region(1);
    let to_b = piece(0, (B - A) as i64 + 4);
    let at = |frame, va, SpaceId(space)| key(frame, va, space);
    // Whose code leads to whose.
    let cases = [
        (own, own, true),
        (own, shared, true),
        (own, SpaceId::GLOBAL, true),
        (own, SpaceId::region(2), false),
        (own, SpaceId::own(8, 0).within(1), false),
        (shared, own, false),
        (shared, SpaceId::GLOBAL, true),
        (SpaceId::GLOBAL, own, false),
        (SpaceId::GLOBAL, SpaceId::GLOBAL, true),
        (SpaceId::FLAT, SpaceId::GLOBAL, false),
    ];
    for (from, to, leads) in cases {
        let b = bench();
        // Only what a program's vCPU does tells of a region's units.
        let vcpus = if from == shared { own } else { from };
        b.cache.quiet(0);
        let start = b.place(at(1, A, from), &to_b).unwrap();
        let exit = b.asked(start);
        assert_eq!(b.follow(exit), Some((B + 4, None)), "nothing is there");
        let tables = b.cache.tables(0, vcpus, EL0).unwrap();
        assert_eq!(b.follow_in(tables, B + 4), None);
        let other = Key {
            ctx: Ctx::TBI,
            ..at(2, B, to)
        };
        b.place(other, &piece(1, 0)).unwrap();
        b.place(at(2, B, to), &piece(4, 0)).unwrap();
        assert_eq!(b.follow(exit), Some((B + 4, None)), "not that word");
        let end = b.place(at(3, B, to), &piece(1, 0)).unwrap();
        let found = leads.then_some(end);
        // Once with the lock and once without: a region's is not for a vCPU whose tables lead elsewhere there.
        let is_regions = to.as_region().is_some();
        let but = found.filter(|_| !is_regions);
        let there = vcpus.leads_to(to).then_some(end);
        let but_there = there.filter(|_| !is_regions);
        let shut = |pc| {
            assert_eq!(pc, B + 4);
            false
        };
        for _ in 0..2 {
            // SAFETY: as in `Bench::origin`.
            let linked = unsafe { b.cache.follow(exit, shut) };
            assert_eq!(linked, Some((B + 4, but)), "{from:?} {to:?}");
            // SAFETY: as in `Bench::origin`.
            let known = unsafe { b.cache.follow_in(tables, B + 4, shut) };
            assert_eq!(known, but_there, "{from:?} {to:?}");
            assert_eq!(b.follow(exit), Some((B + 4, found)), "{from:?} {to:?}");
            assert_eq!(b.follow_in(tables, B + 4), there, "{from:?} {to:?}");
        }
        let is_itself = |way| if is_regions { behind(&b, way).0 } else { way };
        let entered = tables.map(|table| b.cache.look_up(table, B + 4).map(is_itself));
        let its = |table: Table| there.filter(|_| table.space == to || table.space == vcpus);
        assert_eq!(entered, tables.map(|table| its(table).map(|to| to.host)));
        if leads {
            assert_eq!(is_itself(jump(start.host + 3)), end.host);
            b.cache.drop_frame(3);
            assert_eq!(b.asked(start), exit);
            assert_eq!(b.follow(exit), Some((B + 4, None)), "it is asleep");
            assert_eq!(b.follow_in(tables, B + 4), None);
        }
    }
}

#[test]
fn a_vcpu_goes_where_others_went_while_somebody_has_the_lock() {
    let b = bench();
    b.cache.quiet(0);
    let target = (B - A) as i64;
    let [one, other] = [0, 2].map(|word| b.place(key(1, A, 5), &piece(word, target)).unwrap());
    let to = b.place(key(2, B, 5), &piece(0, 0)).unwrap();
    let tables = b.cache.tables(0, SpaceId(5), EL0).unwrap();
    let [table, _] = tables;
    assert_eq!(b.follow(b.asked(one)), Some((B, Some(to))));
    let exit = b.asked(other);

    let held = b.cache.inner.lock();
    assert_eq!(b.follow(exit), Some((B, Some(to))));
    assert_eq!(b.follow_in(tables, B), Some(to));
    drop(held);
    assert_eq!((b.asked(other), b.cache.look_up(table, B)), (exit, None));

    assert_eq!(b.follow(exit), Some((B, Some(to))));
    assert_eq!(b.follow_in(tables, B), Some(to));
    assert_eq!(jump(other.host + 3), to.host);
    assert_eq!(b.cache.look_up(table, B), Some(to.host));

    // Asleep, awake as another unit's page, and gone.
    b.cache.drop_mapping(Some(only(5)), B..=B);
    assert_eq!(b.follow(exit), Some((B, None)));
    assert!(!b.cache.link(exit, to), "found before the drop");
    let again = b.find(&key(2, B, 5), 0).unwrap();
    assert_eq!(b.follow(exit), Some((B, Some(again))));
    b.change(2);
    assert_eq!(b.follow(exit), Some((B, None)));
    assert_eq!(b.follow_in(tables, B), None);
}

#[test]
fn a_unit_linked_to_itself_can_be_dropped() {
    let b = bench();
    let unit = b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    assert!(b.cache.link(b.asked(unit), unit));
    assert_eq!(jump(unit.host + 3), unit.host);
    b.change(1);
    b.asked(unit);
}

#[test]
fn a_unit_that_goes_leaves_the_other_links_to_its_target() {
    // Of three callers one goes and another is linked elsewhere, in either order; then the target.
    for case in 0..12 {
        let (gone, moved, moves_first) = (case % 3, (case + 1 + case / 3 % 2) % 3, case < 6);
        let left = 3 - gone - moved;
        let b = bench();
        let to = b.place(key(9, B, 5), &piece(0, 0)).unwrap();
        let other = b.place(key(8, B, 5), &piece(0, 0)).unwrap();
        let callers = [0, 1, 2].map(|n| {
            let page = A - PAGE * n;
            let unit = piece(0, (B - page) as i64);
            b.place(key(n, page, 5), &unit).unwrap()
        });
        let exits = callers.map(|caller| b.asked(caller));
        assert!(exits.iter().all(|&exit| b.cache.link(exit, to)));
        if moves_first {
            assert!(b.cache.link(exits[moved], other));
        }
        b.change(gone as u64);
        if !moves_first {
            assert!(b.cache.link(exits[moved], other));
        }
        assert_eq!(jump(callers[left].host + 3), to.host, "case {case}");
        b.change(9);
        assert_eq!(b.asked(callers[left]), exits[left], "case {case}");
        assert_eq!(jump(callers[moved].host + 3), other.host, "case {case}");
        b.change(8);
        assert_eq!(b.asked(callers[moved]), exits[moved], "case {case}");
    }
}

#[test]
fn a_unit_goes_from_all_of_its_entries() {
    let b = bench();
    b.cache.quiet(0);
    let mut unit = piece(4, 0);
    unit.entries.push(EntryPoint { word: 5, host: 3 });
    let table = b.cache.table(0, SpaceId(5), EL0).unwrap();
    let mut hosts = Vec::new();
    for _ in 0..2 {
        let first = b.place(key(1, A, 5), &unit).unwrap();
        let second = b.find(&key(1, A, 5), 5).unwrap();
        assert_eq!((second.unit, second.host), (first.unit, first.host + 3));
        assert!(b.cache.enter(table, first) && b.cache.enter(table, second));
        b.change(1);
        for found in [first, second] {
            assert!(!hits(table, found.pc));
            let word = (found.pc % PAGE / 4) as u32;
            assert_eq!(b.find(&key(1, A, 5), word), None);
        }
        b.cache.quiet(0);
        hosts.push(first.host);
    }
    assert_eq!(hosts[0], hosts[1], "its memory was given back once");
}

#[test]
fn links_stay_in_a_space_a_context_or_go_to_what_it_shares() {
    let global = SpaceId::GLOBAL.0;
    let (one, in_one) = (SpaceId::region(1).0, SpaceId(5 << 14 | 1).0);
    let cases = [
        (5, EL0, 5, EL0, true),
        (5, EL0, global, EL0, true),
        (5, EL0, 6, EL0, false),
        (global, EL0, 5, EL0, false),
        (in_one, EL0, one, EL0, true),
        (one, EL0, one, EL0, true),
        (one, EL0, global, EL0, true),
        (5 << 14, EL0, one, EL0, false),
        (in_one, EL0, 5 << 14, EL0, false),
        (one, EL0, in_one, EL0, false),
        (global, EL0, one, EL0, false),
        (global, EL1, global, EL1, true),
        (global, EL0, global, EL1, false),
        (5, EL0, 5, Ctx::FP_TRAPPED, false),
    ];
    for (space, ctx, to_space, to_ctx, allowed) in cases {
        let b = bench();
        let from = b
            .place(
                Key {
                    ctx,
                    ..key(1, A, space)
                },
                &piece(0, (B - A) as i64),
            )
            .unwrap();
        let to = b
            .place(
                Key {
                    ctx: to_ctx,
                    ..key(2, B, to_space)
                },
                &piece(0, 0),
            )
            .unwrap();
        assert_eq!(
            b.cache.link(b.asked(from), to),
            allowed,
            "{space} to {to_space}"
        );
    }
    let b = bench();
    let from = b.place(key(1, A, 5), &piece(0, 4)).unwrap();
    let to = b.place(key(2, B, 5), &piece(0, 0)).unwrap();
    assert!(!b.cache.link(b.asked(from), to), "the exit goes elsewhere");
}

#[test]
fn a_branch_that_may_not_be_linked_asks_with_its_address_from_then_on_if_it_has_it() {
    let one = SpaceId::region(1).0;
    // From a region to a program's own code, and to the region's.
    for (in_rax, to, looks_up) in [
        (true, 5 << 14 | 1, true),
        (false, 5 << 14 | 1, false),
        (true, one, false),
    ] {
        let b = bench();
        let mut unit = piece(0, (B - A) as i64);
        unit.exits[0].in_rax = in_rax;
        let from = b.place(key(1, A, one), &unit).unwrap();
        let to = b.place(key(2, B, to), &piece(0, 0)).unwrap();
        let exit = b.asked(from);
        let before = jump(from.host + 3);
        b.cache.link(exit, to);
        let goes = jump(from.host + 3);
        assert_eq!(goes == b.at.gates().unwrap().lookup, looks_up);
        assert_eq!(goes == before, !in_rax);
    }
}

#[test]
fn a_table_that_no_vcpu_used_is_cleared_of_what_went_when_one_comes_to_it() {
    let programs = [5, 6].map(|asid| SpaceId::own(asid, 0));
    let in_region = programs.map(|space| space.within(1));
    let whose = [(SpaceId::GLOBAL, programs), (SpaceId::region(1), in_region)];
    // How many others go as well: some, as many as are kept, and more.
    let others = [(0, false), (4095, false), (4096, true)];
    for ((shared, spaces), (others, forgets)) in whose
        .into_iter()
        .flat_map(|whose| others.map(|n| (whose, n)))
    {
        let b = bench();
        let [gone, stays] = [1, 2].map(|n| b.place(key(n, A * n, shared.0), &piece(3, 0)));
        let units = [gone.unwrap(), stays.unwrap()];
        let there = |table| units.map(|unit| hits(table, unit.pc));
        let table = |n: usize| b.cache.tables(0, spaces[n], EL0).unwrap()[0];
        let first = table(0);
        assert!(units.iter().all(|&unit| b.cache.enter(first, unit)));
        table(1);
        b.cache.drop_frame(1);
        for _ in 0..others {
            b.cache.inner.lock().lookup.gone[0].note((0, u32::MAX));
        }
        assert_eq!(table(0), first);
        assert_eq!(there(first), [false, !forgets], "{shared:?} {others}");
        // Now it is in use, so nothing is to be made good.
        assert!(b.cache.enter(first, units[1]));
        b.cache.drop_frame(2);
        assert_eq!(there(first), [false; 2]);
    }
}

#[test]
fn each_region_has_its_own_code_at_an_address_for_the_programs_in_it() {
    const OWN: SpaceId = SpaceId::own(5, 1);
    let region = |region: u8| {
        let b = bench();
        let (own, other) = (OWN.within(region), OWN.within(3 - region));
        let shared = [1, 2].map(|n| {
            let key = key(n.into(), A, SpaceId::region(n).0);
            b.place(key, &piece(0, 0)).unwrap()
        });
        let own = [(0, own), (1, other)].map(|(cpu, space)| {
            let table = b.cache.table(cpu, space, EL0).unwrap();
            let found = b.place(key(3, B, space.0), &piece(4, 0)).unwrap();
            assert!(b.cache.enter(table, found));
            (table, found)
        });
        let (table, _) = own[0];
        let [its, others] = [region, 3 - region].map(|n| shared[usize::from(n) - 1]);
        assert!(!b.cache.enter(table, others));
        assert!(b.cache.enter(table, its) && b.cache.enter(own[1].0, others));
        (b, own, its, others)
    };
    // What each drop leaves in the program's table: of its own code, and of its region's.
    type Act = fn(&Cache, u8) -> Moment;
    let cases: &[(&str, Act, [bool; 2], [bool; 2])] = &[
        (
            "the addresses of all",
            |c, _| c.drop_mapping(None, A..=B),
            [false, true],
            [false, true],
        ),
        (
            "an address of the ASID",
            |c, _| c.drop_mapping(Some(SpaceId::all_of(5)), A..=B),
            [false, true],
            [false, true],
        ),
        (
            "an address of another ASID",
            |c, _| c.drop_mapping(Some(SpaceId::all_of(6)), A..=B),
            [true, true],
            [true, true],
        ),
        (
            "an address of the region",
            |c, n| c.drop_mapping(Some(SpaceId::region(n)..=SpaceId::region(n)), A..=B),
            [true, false],
            [true, true],
        ),
        (
            "the ASID",
            |c, _| c.drop_spaces(SpaceId::all_of(5)),
            [false, true],
            [false, true],
        ),
        (
            "another table of the ASID",
            |c, _| c.drop_spaces(SpaceId::own(5, 0).in_any()),
            [true, true],
            [true, true],
        ),
    ];
    for (name, act, left, left_in_other) in cases {
        for n in [1, 2] {
            let (b, own, its, others) = region(n);
            act(&b.cache, n);
            let has = |(table, own): (Table, Found), shared: Found| {
                let has = [own, shared].map(|found| hits(table, found.pc));
                // What has gone is not entered again without a walk.
                assert_eq!([own, shared].map(|found| b.cache.enter(table, found)), has);
                has
            };
            assert_eq!(has(own[0], its), *left, "{name}, in region {n}");
            assert_eq!(
                has(own[1], others),
                *left_in_other,
                "{name}, beside region {n}"
            );
        }
    }
}

/// The unit behind the gate at `gate`, its part, and the address it is for.
fn behind(b: &Bench, gate: u64) -> (u64, u32, u64) {
    let bytes = read::<28>(gate);
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    let to = |at: usize| {
        let distance = word(at).cast_signed();
        (gate + at as u64 + 4).wrapping_add_signed(distance.into())
    };
    assert_eq!(bytes[..2], [0x80, 0xbd]);
    assert_eq!(bytes[6..9], [0, 0x0f, 0x85]);
    assert_eq!(bytes[13..15], [0x48, 0xb8]);
    assert_eq!((bytes[23], to(24)), (JMP, b.at.0));
    let pc = u64::from_le_bytes(bytes[15..23].try_into().unwrap());
    (to(9), word(2) - FLAGS, pc)
}

#[test]
fn a_regions_unit_is_entered_by_its_gate_but_from_its_own_part() {
    const PART: u64 = 1 << SpaceId::PART_BITS;
    let own = SpaceId::own(5, 1).within(1);
    let region = SpaceId::region(1);
    let b = bench();
    let whose = key(1, 3 * PART + B, region.0);
    let to = b.place(whose, &piece(4, 0)).unwrap();
    let ways = [
        (own, A, false),
        (own, 3 * PART + A, false),
        (region, A, false),
        (region, 3 * PART + A, true),
    ];
    let ways = ways.map(|(space, page, straight)| {
        let target = to.pc.wrapping_sub(page).cast_signed();
        let from = b.place(key(2, page, space.0), &piece(0, target)).unwrap();
        assert!(b.cache.link(b.asked(from), to));
        let way = jump(from.host + 3);
        assert_eq!(way == to.host, straight, "{space:?} {page:#x}");
        way
    });
    let gate = ways[0];
    assert_eq!(ways, [gate, gate, gate, to.host], "one is enough");
    assert_eq!(behind(&b, gate), (to.host, 3, to.pc));
    assert_eq!(b.find(&whose, 4), Some(to));

    let [first, shared] = b.cache.tables(0, own, EL0).unwrap();
    assert!(!b.cache.enter_shared([first, shared], to.pc));
    assert!(b.cache.enter(shared, to));
    assert!(!hits(first, to.pc));
    assert!(b.cache.enter_shared([first, shared], to.pc));
    let entries = [first, shared].map(|table| lookup(table, to.pc).host);
    assert_eq!(entries, [gate; 2]);
    b.cache.drop_frame(1);
    assert!(![first, shared].iter().any(|&table| hits(table, to.pc)));
    assert!(!b.cache.enter_shared([first, shared], to.pc));
}

#[test]
fn a_unit_has_gates_for_the_entries_that_somebody_came_to_and_they_go_with_it() {
    let b = bench();
    let whose = key(1, B, SpaceId::region(1).0);
    let words = 0..5;
    let mut unit = piece(0, 0);
    let row = unit.side[0];
    unit.code = vec![0x90; 15];
    unit.used = core::iter::once(words.clone()).collect();
    unit.exits.clear();
    let at = |word| (word, word * 3);
    let entry = |(word, host)| EntryPoint { word, host };
    unit.entries = words.clone().map(at).map(entry).collect();
    let side = |(word, host)| Row { word, host, ..row };
    unit.side = words.clone().map(at).map(side).collect();
    b.cache.quiet(0);
    b.place(whose, &unit).unwrap();
    let without = b.cache.tally().code[0];
    let [first, _] = b
        .cache
        .tables(0, SpaceId::own(5, 1).within(1), EL0)
        .unwrap();
    // Two units with the same entries: each is entered by its own gates.
    let other = b.place(key(2, B, SpaceId::region(2).0), &unit).unwrap();
    let mut gates = BTreeSet::new();
    for _ in 0..2 {
        for word in words.clone().rev() {
            let found = b.find(&whose, word).unwrap();
            assert!(b.cache.enter(first, found));
            let gate = lookup(first, found.pc).host;
            assert_eq!(behind(&b, gate), (found.host, 0, found.pc));
            assert_eq!(b.origin(gate), None);
            gates.insert(gate);
        }
    }
    assert_eq!(gates.len(), 5);
    // Two to a line, beside the units' own.
    assert_eq!(b.cache.tally().code[0], 2 * without + 3 * 64);
    b.change(1);
    b.cache.quiet(0);
    b.change(3);
    assert_eq!(b.cache.tally().code[0], without, "the other's");
    assert_eq!(other.pc, B);
}

#[test]
fn a_regions_unit_looks_into_another_table_and_asks_another_stub() {
    let b = bench();
    let mut unit = piece(0, 0);
    unit.code.extend([1, 1, 0, 0, 0, 0, 0, 0]);
    unit.relocs = vec![
        Reloc::Region { at: 8, add: 16 },
        Reloc::Stub {
            at: 12,
            id: Stub::Lookup,
        },
    ];
    for (space, field, stub) in [(5, 0x101, 0), (SpaceId::region(1).0, 0x111, 0x100)] {
        let host = b.place(key(1, A, space), &unit).unwrap().host;
        assert_eq!(u32::from_le_bytes(read(host + 8)), field);
        let distance = i32::from_le_bytes(read(host + 12));
        assert_eq!(
            (host + 16).wrapping_add_signed(distance.into()),
            b.at.0 + stub
        );
    }
}

#[test]
fn a_dropped_unit_leaves_every_table_it_was_in() {
    let b = bench();
    let shared = b.place(key(1, A, SpaceId::GLOBAL.0), &piece(3, 0)).unwrap();
    let own = b.place(key(2, B, 5), &piece(5, 0)).unwrap();
    let tables = [5, 6].map(|n| b.cache.table(n - 5, SpaceId(n as u32), EL0).unwrap());
    let entry = Entry {
        pc: shared.pc,
        host: shared.host,
    };
    for table in tables {
        assert!(!hits(table, shared.pc));
        assert!(b.cache.enter(table, shared));
        assert_eq!(lookup(table, shared.pc), entry);
    }
    assert!(b.cache.enter(tables[0], own));
    assert!(!b.cache.enter(tables[1], own), "another space's");
    assert!(
        !b.cache
            .enter(b.cache.table(0, SpaceId(5), EL1).unwrap(), own),
        "another context's"
    );
    b.cache.drop_frame(1);
    assert!(!tables.iter().any(|&table| hits(table, shared.pc)));
    assert_eq!(lookup(tables[0], own.pc).host, own.host);
    assert!(!b.cache.enter(tables[0], shared));
}

#[test]
fn an_empty_entry_is_found_by_no_address() {
    let b = bench();
    let table = b.cache.table(0, SpaceId(5), EL0).unwrap();
    // Every entry, by aligned and other addresses, below and above the hole, inside it, and tagged.
    let bases = [0, A, 1 << 47, 1 << 63, 0xa5 << 56, 0xa5 << 56 | A, !255];
    let any = || bases.into_iter().flat_map(|base| base..=base + 255);
    assert!(!any().any(|pc| hits(table, pc)));
    for word in 0..16 {
        let found = b.place(key(1, A, 5), &piece(word, 0)).unwrap();
        assert!(b.cache.enter(table, found) && hits(table, found.pc));
    }
    b.cache.drop_frame(1);
    assert!(!any().any(|pc| hits(table, pc)));
}

#[test]
fn an_entry_that_took_a_dropped_ones_place_stays() {
    let b = bench();
    let table = b.cache.table(0, SpaceId(5), EL0).unwrap();
    let old = b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    let new = b.place(key(2, B, 5), &piece(0, 0)).unwrap();
    assert!(b.cache.enter(table, old) && b.cache.enter(table, new));
    b.cache.drop_frame(1);
    assert_eq!(
        lookup(table, new.pc),
        Entry {
            pc: new.pc,
            host: new.host
        }
    );
}

#[test]
fn each_drop_takes_what_it_names() {
    let global = SpaceId::GLOBAL.0;
    let keys = [
        key(1, A, 5),
        key(1, B, 6),
        key(2, A, 6),
        key(3, A, global),
        key(4, 0u64.wrapping_sub(PAGE), 5),
    ];
    type Act = fn(&Cache) -> Moment;
    let cases: &[(&str, Act, [bool; 5], bool)] = &[
        (
            "frame",
            |c| c.drop_frame(1),
            [false, false, true, true, true],
            false,
        ),
        (
            "a page of a space",
            |c| c.drop_mapping(Some(only(5)), A + 8..=A + 11),
            [false, true, true, false, true],
            true,
        ),
        (
            "a page of all",
            |c| c.drop_mapping(None, A..=A),
            [false, true, false, false, true],
            true,
        ),
        (
            "the last page",
            |c| c.drop_mapping(None, B + PAGE..=u64::MAX),
            [true, true, true, true, false],
            true,
        ),
        (
            "a space",
            |c| c.drop_spaces(only(6)),
            [true, false, false, true, true],
            true,
        ),
        (
            "changed",
            |c| {
                c.drop_changed(|k, w, to| {
                    assert_eq!((w, to.len()), (0, 2));
                    to.copy_from_slice(&[7, if k.frame == 2 { 8 } else { 7 }]);
                    true
                })
            },
            [true, true, false, true, true],
            false,
        ),
    ];
    for (name, act, stay, sleep) in cases {
        let b = bench();
        for key in keys {
            b.place(key, &piece(0, 0)).unwrap();
        }
        let before = b.cache.now();
        act(&b.cache);
        let found = |since| keys.map(|key| b.cache.find(&key, 0, since).is_some());
        assert_eq!(found(before), *stay, "{name}");
        // Who walks the ARM tables only now gets the same frame, or another key.
        let again = if *sleep { [true; 5] } else { *stay };
        assert_eq!(found(b.cache.now()), again, "{name}, by a new walk");
    }
}

#[test]
fn a_vcpu_finds_in_a_table_what_translated_code_would() {
    type Act = fn(&Cache) -> Moment;
    let cases: &[(&str, Act, bool)] = &[
        ("its frame", |c| c.drop_frame(1), false),
        ("its mapping", |c| c.drop_mapping(None, A..=A), false),
        ("its space", |c| c.drop_spaces(only(5)), false),
        ("its words", |c| c.drop_changed(|_, _, _| false), false),
        ("another frame", |c| c.drop_frame(2), true),
        (
            "another space",
            |c| c.drop_mapping(Some(only(6)), A..=A),
            true,
        ),
    ];
    for (name, act, stays) in cases {
        let b = bench();
        let found = b.place(key(1, A, 5), &piece(3, 0)).unwrap();
        let [own, other] = [5, 6].map(|space| b.cache.table(0, SpaceId(space), EL0).unwrap());
        let el1 = b.cache.table(0, SpaceId(5), EL1).unwrap();
        assert_eq!(b.cache.look_up(own, found.pc), None);
        assert!(b.cache.enter(own, found));
        assert_eq!(b.cache.look_up(own, found.pc), Some(found.host));
        assert_eq!(b.cache.look_up(other, found.pc), None);
        assert_eq!(b.cache.look_up(el1, found.pc), None);
        let kernel = Key {
            ctx: EL1,
            ..key(3, B, 5)
        };
        let kernel = b.place(kernel, &piece(0, 0)).unwrap();
        assert!(b.cache.enter(el1, kernel));
        assert_eq!(b.cache.look_up(el1, kernel.pc), Some(kernel.host));
        for near in [1, 4, 64, 256, 1 << 47, 1 << 56] {
            assert_eq!(b.cache.look_up(own, found.pc + near), None, "{near} on");
        }
        act(&b.cache);
        // As every vCPU does after its `quiet`.
        let own = b.cache.table(0, SpaceId(5), EL0).unwrap();
        let still = b.cache.look_up(own, found.pc);
        assert_eq!(still, stays.then_some(found.host), "{name}");
    }
}

#[test]
fn a_translation_that_a_drop_overtook_is_refused() {
    type Act = fn(&Cache) -> Moment;
    let cases: &[(Act, bool)] = &[
        (|c| c.drop_frame(1), true),
        (|c| c.drop_frame(2), false),
        (|c| c.drop_mapping(Some(only(5)), A..=A), true),
        (|c| c.drop_mapping(None, A + PAGE - 1..=A + PAGE), true),
        (|c| c.drop_mapping(None, A + PAGE..=u64::MAX), false),
        (|c| c.drop_mapping(Some(only(6)), 0..=u64::MAX), false),
        (|c| c.drop_spaces(only(5)), true),
        (|c| c.drop_spaces(only(6)), false),
        (|c| c.drop_changed(same), true),
    ];
    for (at, (act, refused)) in cases.iter().enumerate() {
        let b = bench();
        let since = b.cache.now();
        // The page is copied here; then another vCPU changes it and finds nothing to drop.
        act(&b.cache);
        let placed = b
            .cache
            .place(key(1, A, 5), since, None, &image(&piece(0, 0)), &b.at);
        assert_eq!(placed == Err(PlaceError::Overtaken), *refused, "case {at}");
        assert!(
            b.place(key(1, A, 5), &piece(8, 0)).is_ok(),
            "case {at}, again"
        );
    }
    let b = bench();
    let since = b.cache.now();
    for _ in 0..300 {
        b.cache.drop_frame(2);
    }
    let placed = b
        .cache
        .place(key(1, A, 5), since, None, &image(&piece(0, 0)), &b.at);
    assert_eq!(placed, Err(PlaceError::Overtaken), "too long ago to know");
}

#[test]
fn memory_is_used_again_only_after_every_vcpu_was_quiet() {
    let b = bench();
    b.cache.quiet(0);
    let mut frames = 0;
    while b.place(key(frames, A, 5), &piece(0, 0)).is_ok() {
        frames += 1;
    }
    assert_eq!(frames, CODE as u64 / 64);
    let first = b.find(&key(0, A, 5), 0).unwrap();
    let moment = b.cache.drop_frame(0);
    b.change(0);
    assert!(!b.cache.passed(moment));
    assert_eq!(
        b.place(key(frames, A, 5), &piece(0, 0)),
        Err(PlaceError::Full)
    );
    let (id, row) = b.cache.find_host(first.host + 4).unwrap();
    assert_eq!(b.cache.key(id), Some(key(0, A, 5)));
    assert_eq!(row.word, 1, "a vCPU may still be in it");

    b.cache.quiet(0);
    assert!(b.cache.passed(moment));
    let next = b.place(key(frames, A, 5), &piece(2, 0)).unwrap();
    assert_eq!(next.host, first.host);
    assert_ne!(next.unit, first.unit);
    assert_eq!(b.cache.key(first.unit), None);
}

#[test]
fn the_pages_that_came_first_make_room() {
    let b = bench();
    b.cache.quiet(0);
    let kernel = Key {
        ctx: EL1,
        ..key(99, B, 5)
    };
    b.place(kernel, &piece(0, 0)).unwrap();
    let since = b.cache.now();
    // The last unit is of the oldest page, which gets no younger by it.
    let units = CODE as u64 / 64;
    let page = |frame| key(frame, A, frame as u32 % 2);
    for frame in 0..units - 1 {
        b.place(page(frame), &piece(0, 0)).unwrap();
        b.set_digest(&page(frame), PageDigest(frame));
    }
    b.place(page(0), &piece(2, 0)).unwrap();
    assert_eq!(
        b.place(page(units), &piece(0, 0)),
        Err(PlaceError::Full),
        "there is room"
    );

    let moment = b.cache.make_room(EL0);
    let share = units / u64::from(ROOM);
    let gone = |frame| b.find(&page(frame), 0).is_none();
    let expected = |frame| frame < share - 1;
    assert!((0..units - 1).all(|frame| gone(frame) == expected(frame)));
    assert!(b.find(&kernel, 0).is_some());

    assert!(!b.cache.passed(moment));
    assert_eq!(b.cache.make_room(EL0), moment, "what waits is room enough");
    assert!(!gone(share));
    b.cache.quiet(0);
    assert!(b.cache.passed(moment));
    for frame in units..units + share {
        // Nothing the units are made from has changed, so what was copied before is still good.
        let placed = b
            .cache
            .place(page(frame), since, None, &image(&piece(0, 0)), &b.at);
        assert!(placed.is_ok(), "{frame}: {placed:?}");
    }

    b.cache.make_room(EL1);
    assert!(b.find(&kernel, 0).is_none());
    assert!(!gone(share), "EL0's stay when EL1 needs room");

    let digest = |frame: u64| b.cache.digest(&page(frame));
    assert!((0..units - 1).all(|frame| digest(frame) == Some(PageDigest(frame))));
    b.change(1);
    assert_eq!((digest(0), digest(1)), (Some(PageDigest(0)), None));
    assert_eq!(digest(2), Some(PageDigest(2)));
    b.cache.drop_changed(same);
    assert_eq!((digest(0), digest(2)), (None, None));
}

#[test]
fn pages_that_sleep_make_room_before_all_others() {
    let b = bench();
    let pages: Vec<Key> = (0..6).map(|n| key(n, A + n * PAGE, 5)).collect();
    for &page in &pages {
        b.place(page, &piece(0, 0)).unwrap();
    }
    // The third falls asleep, the second does and wakes, the fifth falls asleep.
    for (n, wakes) in [(2, false), (1, true), (4, false)] {
        let va = pages[n].va_page;
        b.cache.drop_mapping(None, va..=va);
        assert!(!wakes || b.find(&pages[n], 0).is_some());
    }
    let left = || {
        let inner = b.cache.inner.lock();
        let there = |page: &&Key| inner.pages.contains_key(page);
        pages.iter().filter(there).map(|page| page.frame).collect()
    };
    for (gone, rest) in [
        (2, vec![0, 1, 3, 4, 5]),
        (4, vec![0, 1, 3, 5]),
        (0, vec![1, 3, 5]),
        (3, vec![1, 5]),
        (5, vec![1]),
    ] {
        let oldest = b.cache.inner.lock().oldest(0..2);
        assert_eq!(oldest, Some(pages[gone]));
        b.cache.inner.lock().cut(&pages[gone], None);
        let now: Vec<u64> = left();
        assert_eq!(now, rest);
    }
}

#[test]
fn making_room_again_and_again_drops_everything() {
    let b = bench();
    for frame in 0..CODE as u64 / 64 {
        b.place(key(frame, A, 5), &piece(0, 0)).unwrap();
    }
    for _ in 0..ROOM {
        b.cache.quiet(0);
        b.cache.make_room(EL0);
        b.cache.quiet(0);
        // Whoever places a unit frees what was dropped before.
        while b.cache.inner.lock().unfreed[0] > 0 {
            assert!(b.cache.reclaim(&mut b.cache.inner.lock()));
        }
    }
    let mut whole = piece(0, 0);
    whole.code.resize(CODE - 64, 0x90);
    b.place(key(99, A, 5), &whole).unwrap();
}

#[test]
fn a_page_has_a_digest_as_long_as_it_has_units() {
    let b = bench();
    let key = key(1, A, 5);
    assert_eq!(b.cache.digest(&key), None);
    b.place(key, &piece(0, 0)).unwrap();
    assert_eq!(b.cache.digest(&key), None);
    b.cache
        .place(
            key,
            b.cache.now(),
            Some(PageDigest(1)),
            &Image::new(&piece(2, 0), &WORDS).unwrap(),
            &b.at,
        )
        .unwrap();
    assert_eq!(b.cache.digest(&key), Some(PageDigest(1)));
    b.place(key, &piece(4, 0)).unwrap();
    assert_eq!(b.cache.digest(&key), Some(PageDigest(1)));
    let elsewhere = Key {
        space: SpaceId(77),
        ..key
    };
    assert_eq!(
        b.cache.digest(&elsewhere),
        Some(PageDigest(1)),
        "the same frame"
    );
    let other = Key { frame: 2, ..key };
    assert_eq!(b.cache.digest(&other), None);
    b.cache.drop_frame(1);
    assert_eq!(b.cache.digest(&key), None, "it may have changed");
    b.cache.compare(1, b.cache.now(), &WORDS);
    assert!(b.find(&key, 0).is_some());
    assert_eq!(b.cache.digest(&key), None, "where it has no units");
}

#[test]
fn units_of_the_same_bytes_stay_when_their_frame_is_said_to_change() {
    let b = bench();
    b.cache.quiet(0);
    let [here, there] = [key(1, A, 5), key(1, B, 6)];
    // Of words 0 and 1, and of 8 and 9.
    let units = [(here, 0), (here, 8), (there, 0), (there, 8)];
    let hosts = units.map(|(key, word)| b.place(key, &piece(word, 0)).unwrap().host);
    let found = |since| units.map(|(key, word)| b.cache.find(&key, word, since).map(|f| f.host));
    let moment = b.cache.drop_frame(1);
    assert!(!b.cache.passed(moment), "vCPU 0 may be in one");
    let old = b.cache.now();
    assert_eq!(b.cache.drop_frame(1), moment, "nothing new to wait for");
    assert_eq!(found(b.cache.now()), [None; 4], "nobody has compared them");
    b.cache.compare(1, old, &WORDS);
    assert_eq!(
        found(b.cache.now()),
        [None; 4],
        "the copy was from between the two"
    );
    b.cache.compare(2, b.cache.now(), &WORDS);
    assert_eq!(found(b.cache.now()), [None; 4], "it was of another frame");
    let new = b
        .cache
        .place(here, b.cache.now(), None, &image(&piece(4, 0)), &b.at);
    assert_eq!(
        new,
        Err(PlaceError::Overtaken),
        "beside units that may be wrong"
    );
    let mut words = WORDS;
    words[9] = 0;
    b.cache.compare(1, b.cache.now(), &words);
    let [first, _, third, _] = hosts.map(Some);
    assert_eq!(found(b.cache.now()), [first, None, third, None]);
    // A frame without units is not remembered as changed.
    b.cache.drop_frame(1);
    b.cache.make_room(EL0);
    assert!(b.cache.inner.lock().changed.is_empty());
}

#[test]
fn a_vcpu_in_code_that_changed_goes_on_there_until_it_is_quiet() {
    let b = bench();
    let (here, elsewhere) = (key(1, A, 5), key(2, B, 5));
    let table = b.cache.table(0, here.space, EL0).unwrap();
    // A loop in the page, and a way to it from another page.
    let first = b.place(here, &piece(0, 32)).unwrap();
    let second = b.place(here, &piece(8, 0)).unwrap();
    let before = b.place(elsewhere, &piece(0, A as i64 - B as i64)).unwrap();
    let [out, back, way] = [first, second, before].map(|found| b.asked(found));
    assert!(b.cache.link(out, second) && b.cache.link(back, first) && b.cache.link(way, first));
    b.cache.enter(table, first);
    let stays = || jump(first.host + 3) == second.host && jump(second.host + 3) == first.host;

    // vCPU 0 is in the loop, and another one changes it.
    b.cache.quiet(0);
    let moment = b.cache.drop_frame(1);
    assert!(stays() && !b.cache.passed(moment), "the `dsb` waits for it");
    let ways = |to| jump(before.host + 3) == to || hits(table, A);
    assert!(!ways(first.host), "nobody comes there any more");
    // A third one comes there before vCPU 0 is quiet.
    let mut words = WORDS;
    words[8] = 0;
    b.cache.compare(1, b.cache.now(), &words);
    assert!(!b.cache.passed(moment));
    assert!(
        !b.cache.reclaim(&mut b.cache.inner.lock()),
        "vCPU 0 may be in it"
    );
    assert_eq!(read::<3>(second.host), [0x90; 3]);

    b.cache.quiet(0);
    assert!(b.cache.passed(moment));
    let again = b.find(&here, 0).unwrap();
    assert_eq!((again.host, b.find(&here, 8)), (first.host, None));
    assert_eq!(b.asked(again), out, "what it led to is gone");
    // What was found before is no way back.
    b.cache.enter(table, first);
    b.cache.enter(table, second);
    assert!(!b.cache.link(b.asked(before), first) && !b.cache.link(out, second));
    assert!(!ways(first.host) && !hits(table, A + 32));
}

#[test]
fn code_that_changed_and_changed_back_is_only_what_was_made_of_the_last_words() {
    let b = bench();
    let key = key(1, A, 5);
    let first = b.place(key, &piece(0, 0)).unwrap();
    // The guest writes others and runs them, which is allowed to run the old ones.
    let mut others = WORDS;
    (others[0], others[1], others[8]) = (1, 2, 3);
    let place = |unit| {
        b.cache.place(
            key,
            b.cache.now(),
            None,
            &Image::new(unit, &others).unwrap(),
            &b.at,
        )
    };
    place(&piece(8, 0)).unwrap();
    // It writes the first ones again, and only now says so.
    b.cache.drop_frame(1);
    b.cache.compare(1, b.cache.now(), &WORDS);
    assert_eq!(b.find(&key, 0).map(|found| found.host), Some(first.host));
    assert_eq!(b.find(&key, 8), None, "it was made of the others");
}

#[test]
fn a_word_that_met_tags_is_told_to_whoever_translates_its_frame() {
    let b = bench();
    let tagged = |frame| {
        let mut words = vec![9];
        b.cache.tagged(frame, &mut words);
        words
    };
    let origin = |found: Found| b.origin(found.host + 3).unwrap();
    let here = key(0x4000, 0x8000, 1);
    let digest = PageDigest(1);
    let [first, other] = [4, 8].map(|word| b.place(here, &piece(word, 0)).unwrap());
    b.set_digest(&here, digest);

    // Its second word: the first time may be the last.
    let met = origin(first);
    assert!(!b.cache.met(&met));
    assert_eq!((b.find(&here, 4), tagged(0x4000)), (Some(first), vec![]));
    assert!(b.cache.met(&met));
    assert_eq!((b.find(&here, 4), tagged(0x4000)), (None, vec![5]));
    assert_eq!(b.find(&here, 8), Some(other), "met none");
    // Another vCPU may still be in the unit, whose slot may be another's by then.
    let again = b.place(here, &piece(4, 0)).unwrap();
    assert!(b.cache.met(&met));
    assert_eq!(b.find(&here, 4), Some(again));

    // One of a translation from before drops at once, and takes the page along.
    let there = key(0x4000, 0xc000, 2);
    let late = b.place(there, &piece(4, 0)).unwrap();
    b.set_digest(&there, digest);
    assert!(b.cache.met(&origin(late)));
    assert_eq!(b.find(&there, 4), None);
    assert_eq!(b.cache.digest(&there), Some(digest), "for the file");

    for _ in 0..2 {
        b.cache.met(&origin(other));
    }
    assert_eq!(tagged(0x4000), [5, 9]);
    assert_eq!(tagged(0x8000), []);
    let _ = b.cache.drop_frame(0x8000);
    assert_eq!(tagged(0x4000), [5, 9]);
    let _ = b.cache.drop_frame(0x4000);
    b.cache.compare(0x4000, b.cache.now(), &WORDS);
    assert_eq!(
        tagged(0x4000),
        [5, 9],
        "the unit that is left is of the same words"
    );
    b.change(0x4000);
    assert_eq!(tagged(0x4000), [], "they are other words now");

    // Where no unit is left to compare, they may be.
    let last = origin(b.place(here, &piece(4, 0)).unwrap());
    assert!(b.cache.met(&last), "it was met before");
    assert_eq!((b.find(&here, 4), tagged(0x4000)), (None, vec![5]));
    let _ = b.cache.drop_frame(0x4000);
    assert_eq!(tagged(0x4000), []);
}

#[test]
fn slots_and_exits_are_used_again() {
    let b = bench();
    let mut unit = piece(0, 0);
    unit.code.extend([0x90, 0x90, 0x90, JMP, 0, 0, 0, 0]);
    unit.exits.push(Exit {
        host: 11,
        target: 0,
        in_rax: false,
    });
    for _ in 0..10 {
        for frame in 0..3 {
            b.place(key(frame, A, 5), &unit).unwrap();
        }
        for frame in 0..3 {
            b.change(frame);
        }
    }
    // Nobody is waited for, so each page is freed before the next is cut, but for the last.
    let inner = b.cache.inner.lock();
    assert!(inner.slots.len() <= 4, "{}", inner.slots.len());
    assert!(inner.exits.len() <= 8, "{}", inner.exits.len());
}

#[test]
fn a_drop_waits_for_a_unit_that_was_dropped_for_another_reason() {
    let b = bench();
    b.cache.quiet(0);
    b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    // Dropped to make room, with vCPU 0 still in it; then its bytes change.
    let room = b.cache.make_room(EL0);
    assert_eq!(b.cache.drop_frame(1), room);
    assert_eq!(b.cache.drop_changed(same), room);
    assert!(!b.cache.passed(room));
    assert!(
        b.cache.passed(b.cache.drop_frame(2)),
        "that is another frame's"
    );
    b.cache.quiet(0);
    assert!(b.cache.passed(b.cache.drop_frame(1)));
}

#[test]
fn a_search_for_changed_units_waits_for_what_others_dropped_meanwhile() {
    const UNITS: u64 = 4096;
    let b = bench_of(UNITS as usize * 64);
    b.cache.quiet(0);
    for frame in 0..UNITS {
        b.place(key(frame, A, 5), &piece(0, 0)).unwrap();
    }
    // The last unit's words have changed. Either call may be the one that drops it.
    let last = UNITS - 1;
    let [ready, searching] = [false; 2].map(AtomicBool::new);
    let moment = std::thread::scope(|scope| {
        scope.spawn(|| {
            ready.store(true, Ordering::Relaxed);
            while !searching.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
            b.cache.drop_frame(last);
        });
        while !ready.load(Ordering::Relaxed) {
            core::hint::spin_loop();
        }
        b.cache.drop_changed(|key, word, to| {
            searching.store(true, Ordering::Relaxed);
            same(key, word, to) && key.frame != last
        })
    });
    assert!(b.find(&key(last, A, 5), 0).is_none());
    assert!(!b.cache.passed(moment), "vCPU 0 may still be in it");
    b.cache.quiet(0);
    assert!(b.cache.passed(moment));
}

#[test]
fn who_goes_in_is_kept_out_by_what_is_waited_for_and_not_by_what_makes_room() {
    let b = bench();
    b.cache.quiet(0);
    let moment = b.cache.drop_tables();
    b.cache.go_in(0);
    assert_eq!(b.cache.missed(0), None, "room for another");
    assert!(!b.cache.let_go(moment), "it is in code");
    b.cache.come_out(0);
    assert!(b.cache.let_go(moment));
    b.cache.go_in(0);
    assert_eq!(b.cache.missed(0), Some(moment));
    b.cache.come_out(0);
    b.cache.quiet(0);
    b.cache.go_in(0);
    assert_eq!(b.cache.missed(0), None);
    assert!(b.cache.let_go(moment));
}

#[test]
fn a_quiet_before_the_cut_does_not_count() {
    let b = bench();
    b.cache.quiet(0);
    b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    // The drop is noted by now, but vCPU 0 can still get to the unit.
    let moment = b.cache.drop_changed(|_, _, _| {
        b.cache.quiet(0);
        false
    });
    assert!(!b.cache.passed(moment));
}

#[test]
fn a_new_space_gets_the_table_of_one_that_was_dropped_when_nobody_has_it() {
    let b = bench();
    let global = b.place(key(1, B, SpaceId::GLOBAL.0), &piece(1, 0)).unwrap();
    let table = |space| b.cache.table(0, SpaceId(space), EL0).unwrap();
    b.cache.quiet(0);
    let old = table(5);
    let own = b.place(key(2, A, 5), &piece(0, 0)).unwrap();
    assert!(b.cache.enter(old, own) && b.cache.enter(old, global));
    b.cache.drop_spaces(only(5));
    assert_eq!(b.cache.look_up(old, own.pc), None);
    assert_eq!(b.cache.look_up(old, global.pc), Some(global.host));
    assert_ne!(table(6).at, old.at, "a vCPU may have it");

    b.cache.quiet(0);
    assert_eq!(table(5).at, old.at, "the space goes on");
    assert_ne!(table(7).at, old.at, "it is in use again");

    b.cache.drop_spaces(only(5));
    let own = b.place(key(2, A, 5), &piece(0, 0)).unwrap();
    assert!(b.cache.enter(old, own));
    b.cache.quiet(0);
    assert_ne!(table(8).at, old.at, "it was written to");

    b.cache.drop_spaces(only(5));
    b.cache.quiet(0);
    let new = table(9);
    assert_eq!(new.at, old.at);
    assert!(!b.cache.enter(old, global), "it is another space's");
    for pc in [own.pc, global.pc] {
        assert_eq!(b.cache.look_up(new, pc), None);
    }
}

#[test]
fn the_table_of_all_spaces_takes_only_units_of_all_spaces() {
    let b = bench();
    let own = b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    let global = b.place(key(1, A, SpaceId::GLOBAL.0), &piece(0, 0)).unwrap();
    let table = b.cache.table(0, SpaceId::GLOBAL, EL0).unwrap();
    assert!(!b.cache.enter(table, own));
    assert_eq!(b.cache.look_up(table, own.pc), None);
    assert!(b.cache.enter(table, global));
    b.cache.drop_spaces(only(5));
    assert_eq!(b.cache.look_up(table, global.pc), Some(global.host));
    b.cache.drop_mapping(Some(only(5)), A..=A);
    assert_eq!(b.cache.look_up(table, global.pc), None);
}

#[test]
fn a_vcpu_that_is_away_is_not_waited_for() {
    let b = bench();
    b.cache.quiet(0);
    b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    b.place(key(2, A, 5), &piece(0, 0)).unwrap();
    b.cache.away(0);
    let moment = b.cache.drop_frame(1);
    assert!(b.cache.passed(moment));
    b.cache.quiet(0);
    assert!(b.cache.passed(moment));
    assert!(!b.cache.passed(b.cache.drop_frame(2)));
    assert!(
        b.cache.passed(b.cache.drop_frame(3)),
        "nothing was made of it"
    );
}

#[test]
fn only_a_units_own_code_has_rows() {
    let b = bench();
    let found = b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    let word = |at: u64| b.cache.find_host(found.host + at).map(|(_, row)| row.word);
    assert_eq!(
        [0, 2, 3, 7, 8, 64].map(word),
        [Some(0), Some(0), Some(1), Some(1), None, None]
    );
    assert_eq!(b.cache.find_host(found.host - 1), None);
}

#[test]
fn the_origin_of_code_is_its_instruction_and_where_the_registers_are() {
    let b = bench();
    let mut unit = piece(6, 0);
    let homes = [Home::Reg(3); 32];
    unit.maps = vec![RegisterMap { x: homes, v: homes }];
    unit.side[1].map = MapId(1);
    let mut words = WORDS;
    words[7] = 0xd503_201f;
    let key = key(1, A, 5);
    b.cache
        .place(
            key,
            b.cache.now(),
            None,
            &Image::new(&unit, &words).unwrap(),
            &b.at,
        )
        .unwrap();
    let host = b.find(&key, 6).unwrap().host;
    let first = b.origin(host + 2).unwrap();
    assert_eq!(
        (first.start, first.pc, first.instruction),
        (host, A + 24, Some(7))
    );
    assert_eq!((first.key, first.map), (key, None));
    let second = b.origin(host + 3).unwrap();
    assert_eq!(
        (second.start, second.pc, second.instruction),
        (host + 3, A + 28, Some(words[7]))
    );
    assert_eq!(second.map.as_ref(), unit.maps.first());

    // A fault before what is done once, and one behind it.
    let mut once = second;
    once.row.commit = 2;
    let on = [0, 1, 2, 5].map(|at| once.mended(once.start + at) - once.start);
    assert_eq!(on, [0, 0, 2, 5]);
}

#[test]
fn a_vcpu_learns_where_it_left_a_unit_while_others_place_and_drop_units() {
    let b = bench();
    b.cache.quiet(0);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for turn in 0..20_000_u64 {
                let frame = turn % 48;
                match b.cache.place(
                    key(frame, A, 5),
                    b.cache.now(),
                    None,
                    &image(&piece(frame as u32, 0)),
                    &b.at,
                ) {
                    Ok(_) => {}
                    Err(PlaceError::Full) => std::thread::yield_now(),
                    Err(error) => panic!("{error:?}"),
                }
                b.change((turn * 7) % 48);
            }
            done.store(true, Ordering::Relaxed);
        });
        let mut left = 0;
        for turn in 0_u64.. {
            if left > 0 && done.load(Ordering::Relaxed) {
                break;
            }
            b.cache.quiet(0);
            let its = key(turn % 48, A, 5);
            let Some(found) = b.find(&its, its.frame as u32) else {
                continue;
            };
            for _ in 0..turn % 64 {
                core::hint::spin_loop();
            }
            let origin = b.origin(found.host + 3).unwrap();
            assert_eq!((origin.key, origin.start), (its, found.host + 3));
            assert_eq!(origin.pc, found.pc + 4);
            left += 1;
        }
    });
}

#[test]
fn only_a_drop_of_tables_or_spaces_has_a_vcpu_ask_for_its_table_again() {
    let b = bench();
    b.cache.quiet(0);
    let to = b.place(key(1, A, 5), &piece(0, 0)).unwrap();
    let mut table = b.cache.table(0, SpaceId(5), EL0).unwrap();
    let mut seen = b.cache.tables_dropped();
    type Act = fn(&Cache) -> Moment;
    let cases: [(Act, bool); 5] = [
        (|c| c.drop_mapping(Some(only(5)), A..=A), false),
        (|c| c.drop_mapping(None, 0..=u64::MAX), false),
        (|c| c.drop_frame(1), false),
        (|c| c.drop_spaces(only(5)), true),
        (Cache::drop_tables, true),
    ];
    for (case, (act, again)) in cases.into_iter().enumerate() {
        act(&b.cache);
        b.cache.quiet(0);
        let now = b.cache.tables_dropped();
        assert_eq!(now != seen, again, "{case}");
        if again {
            (table, seen) = (b.cache.table(0, SpaceId(5), EL0).unwrap(), now);
        }
        b.cache.compare(1, b.cache.now(), &WORDS);
        let to = b.find(&key(1, A, 5), 0).unwrap_or(to);
        assert!(b.cache.enter(table, to), "{case}: the table is in use");
    }
}

#[test]
fn the_tables_asked_for_longest_ago_make_room_and_wait_for_the_vcpus_in_them() {
    let b = bench();
    b.cache.quiet(0);
    // Room for 16 tables of 256 bytes.
    for space in 0..16 {
        b.cache.table(0, SpaceId(space), EL0).unwrap();
    }
    assert!(b.cache.table(0, SpaceId(16), EL0).is_none());
    let first = b.cache.table(0, SpaceId(0), EL0).unwrap();
    let moment = b.cache.drop_tables();
    assert!(!b.cache.passed(moment));
    assert!(
        b.cache.table(0, SpaceId(1), EL0).is_none(),
        "a vCPU is in it"
    );
    b.cache.quiet(0);
    assert!(b.cache.passed(moment));
    // An eighth of them are gone, and the first was asked for again before.
    assert_eq!(b.cache.table(0, SpaceId(0), EL0), Some(first));
    for space in 3..18 {
        let there = b.cache.table(0, SpaceId(space), EL0);
        assert!(there.is_some(), "space {space}");
    }
    assert!(b.cache.table(0, SpaceId(18), EL0).is_none());
    // One of a space that has ended goes before all others.
    let second = b.cache.table(0, SpaceId(3), EL0);
    b.cache.drop_spaces(only(17));
    b.cache.drop_tables();
    b.cache.quiet(0);
    assert_eq!(b.cache.table(0, SpaceId(3), EL0), second);
    for space in [18, 19] {
        let there = b.cache.table(0, SpaceId(space), EL0);
        assert!(there.is_some(), "space {space}");
    }
    assert_eq!(b.cache.table(0, SpaceId(0), EL0), None, "it was first");
}

#[test]
fn a_drop_for_an_asid_is_for_all_tables_it_is_used_for() {
    const ONE: SpaceId = SpaceId::own(5, 1);
    let spaces = |asid| [0, 1, 255].map(|number| SpaceId::own(asid, number).0);
    type Drop = fn(&Cache) -> Moment;
    let drops: [(Drop, bool, bool); 4] = [
        (
            |c| c.drop_mapping(Some(SpaceId::all_of(5)), A..=A),
            true,
            true,
        ),
        (
            |c| c.drop_mapping(Some(SpaceId::all_of(5)), B..=B),
            false,
            true,
        ),
        (|c| c.drop_spaces(SpaceId::all_of(5)), true, false),
        (|c| c.drop_spaces(ONE..=ONE), true, false),
    ];
    for (n, (drop, own, global)) in drops.into_iter().enumerate() {
        let b = bench();
        let pages = |asid| spaces(asid).map(|space| key(1, A, space));
        let shared = [A, B].map(|va| key(1, va, SpaceId::GLOBAL.0));
        let (its, others) = (pages(5), [pages(4), pages(6)].concat());
        let since = b.cache.now();
        for key in its.iter().chain(&others).chain(&shared) {
            b.place(*key, &piece(0, 0)).unwrap();
        }
        let _: Moment = drop(&b.cache);
        let gone = |key: &Key| {
            // Neither is a unit placed that an older walk is for.
            let late = b
                .cache
                .place(*key, since, None, &image(&piece(1, 0)), &b.at);
            let gone = b.cache.find(key, 0, since).is_none();
            assert_eq!(gone, late == Err(PlaceError::Overtaken), "{n}: {key:?}");
            gone
        };
        assert_eq!(
            its.iter().map(gone).collect::<Vec<_>>(),
            [own && n != 3, own, own && n != 3],
            "{n}"
        );
        assert!(!others.iter().any(gone), "{n}");
        assert_eq!(
            shared.iter().filter(|key| gone(key)).count(),
            usize::from(global),
            "{n}"
        );
    }
}

#[test]
fn a_space_that_ends_gives_its_tables_back() {
    let b = bench();
    // Room for 16 tables of 256 bytes.
    for space in 0..100 {
        assert!(
            b.cache.table(0, SpaceId(space), EL0).is_some(),
            "space {space}"
        );
        b.cache.drop_spaces(only(space));
    }
}

#[test]
fn a_unit_with_words_past_its_page_is_refused() {
    let made = Image::new(&piece(4095, 0), &WORDS);
    assert_eq!(made.err(), Some(Malformed::Used));
}
