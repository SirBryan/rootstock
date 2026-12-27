//! The memory behind each vCPU's shadow page tables, and what `mmu` needs of the CPU to use them.
//!
//! Every table has the monitor's slot, whose entries are the same for all and never change.
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering::*};

use mmu::{Hardware, SETS, Shadow, Shape, Tables};

use crate::frames::FRAME;
use crate::heap::{reach, zeroed};
use crate::layout;
use crate::lock::Once;
use crate::paging::ADDRESS;
use crate::x86::{self, CR4_PCIDE, CR4_PGE};
use crate::{apic, guest, heap, log, patience, start};

/// 64 bits of a table.
const WORD: u64 = 8;

struct Memory {
    shape: Shape,
    /// The physical address of what all vCPUs share.
    shared: u64,
    shared_words: usize,
    /// Of each vCPU's own words, which are a power of two of them.
    cpus: Vec<u64>,
    cpu_bits: u32,
    /// Of the words about each page of the ARM system's RAM.
    pages: u64,
    /// The first ARM-physical address of those.
    ram: u64,
    /// The CPU's TLB tells tables apart by a tag.
    tags: bool,
    /// It has the instruction that empties the TLB at once.
    invpcid: bool,
}

static MEMORY: Once<Memory> = Once::new();

/// Takes the memory from the heap: half of what is left. The first vCPU calls it once.
pub(crate) fn make(cpus: usize) {
    /// 32 MiB, whose last tables map 16 GiB.
    const MOST: u32 = 13;
    /// 128 KiB. A vCPU that sleeps through more `TLBI`s than this throws all its tables away: macOS does some 15,000 in a busy
    /// second, and an idle vCPU may sleep for some 100 ms. To work through as many takes about as long as to fill a few hundred
    /// pages again, so more would gain little.
    const LOG: usize = 8192;
    /// Large pages of the RAM are told apart by whole ones.
    const LARGE: u64 = 1 << 21;
    /// macOS does some hundred `TLBI`s of all in a second when much is going on.
    const SETTLED: u32 = 32;
    let ram = start::boot().ram;
    let pages = if ram.at.is_multiple_of(LARGE) {
        (ram.len / LARGE * LARGE / FRAME) as usize
    } else {
        0
    };
    let order = (heap::left() / 2 / cpus as u64)
        .checked_ilog2()
        .unwrap_or_default()
        .min(MOST);
    // Each vCPU has a power of two of frames, of which the first few hold words about the others and the RAM.
    let all = 1usize << order;
    let shape = |frames| Shape {
        cpus,
        frames,
        sets: SETS,
        log: LOG,
        pages,
        settled: SETTLED,
    };
    let fits = |frames: &usize| shape(*frames).cpu_words() <= all * 512;
    let shape = shape((1..all).rev().find(fits).unwrap_or_default());
    let shared = (shape.shared_words() / 512).next_power_of_two().ilog2();
    let of_pages = (pages / 512).max(1).next_power_of_two().ilog2();
    let (Some(shared), Some(cpus), Some(of_pages)) = (
        zeroed(shared as usize),
        (0..cpus).map(|_| zeroed(order as usize)).collect(),
        zeroed(of_pages as usize),
    ) else {
        log::crash(format_args!("the heap has no room for page tables"))
    };
    MEMORY.set(Memory {
        shape,
        shared,
        shared_words: shape.shared_words(),
        cpus,
        cpu_bits: order + 9,
        pages: of_pages,
        ram: ram.at,
        tags: x86::read_cr4() & CR4_PCIDE != 0,
        invpcid: x86::cpuid(7, 0).ebx & 1 << 10 != 0,
    });
}

/// Tables of vCPU `number`, which holds none yet.
pub(crate) fn shadow(number: usize) -> Shadow {
    let slot = layout::get().slot;
    let at = start::bare() + slot as u64 * WORD;
    // SAFETY: the monitor's own table, which nobody changes any more.
    let ours = unsafe { reach(at).cast::<u64>().read() };
    let here = Here { number };
    Shadow::new(&here, MEMORY.get().shape, number, Some((slot, ours)))
}

/// The vCPU that asks.
#[derive(Clone, Copy)]
pub(crate) struct Here {
    pub(crate) number: usize,
}

/// The physical address of a word.
fn physical(word: usize) -> u64 {
    let m = MEMORY.get();
    let (start, word) = match word.checked_sub(m.shared_words) {
        None => (m.shared, word),
        Some(own) => match m.cpus.get(own >> m.cpu_bits) {
            Some(cpu) => (*cpu, own & ((1 << m.cpu_bits) - 1)),
            None => (m.pages, word - m.shape.states()),
        },
    };
    start + word as u64 * WORD
}

fn at(word: usize) -> &'static AtomicU64 {
    // SAFETY: a word of the tables' memory, which is mapped for good. All accesses are atomic: other
    // vCPUs read it, and so does the CPU by itself.
    unsafe { AtomicU64::from_ptr(reach(physical(word)).cast()) }
}

impl Tables for Here {
    fn read(&self, at: u64) -> Option<u64> {
        // SAFETY: eight bytes of the ARM system's memory, which ends at a multiple of any page. Others
        // may be writing them, so they are read at once.
        Some(unsafe { AtomicU64::from_ptr(guest::ram(at)?.cast()) }.load(Acquire))
    }
}

impl Hardware for Here {
    fn load(&self, word: usize) -> u64 {
        at(word).load(Acquire)
    }

    fn store(&self, word: usize, value: u64) {
        at(word).store(value, Release);
    }

    fn clear(&self, word: usize, words: usize) {
        for word in word..word + words {
            self.store(word, 0);
        }
    }

    fn copy(&self, from: usize, to: usize, words: usize) {
        for n in 0..words {
            self.store(to + n, self.load(from + n));
        }
    }

    fn add(&self, word: usize, value: u64) -> u64 {
        at(word).fetch_add(value, SeqCst)
    }

    fn fence(&self) {
        core::sync::atomic::fence(SeqCst);
    }

    fn frame(&self, word: usize) -> u64 {
        physical(word)
    }

    fn forget(&self, va: u64) {
        // Whoever changes the way to a table counts on it that all pointers to tables go as well. With `EFER.TCE`, which is off,
        // AMD's CPUs would drop only those on the way to this address.
        x86::invlpg(va);
    }

    fn forget_space(&self) {
        // SAFETY: the same tables again. Without bit 63 the tag's entries go.
        unsafe { x86::write_cr3(x86::read_cr3()) };
    }

    fn forget_all(&self) {
        if MEMORY.get().invpcid {
            // SAFETY: the CPU has it.
            return unsafe { x86::invpcid_all() };
        }
        let now = x86::read_cr4();
        // SAFETY: only whether entries outlive a change of tables. Any change of it empties the TLB.
        unsafe { x86::write_cr4(now & !CR4_PGE) };
        // SAFETY: as before.
        unsafe { x86::write_cr4(now) };
    }

    fn use_tables(&self, root: u64, tag: u16, keep: bool) {
        let root = root & ADDRESS;
        let value = if MEMORY.get().tags {
            root | u64::from(tag) | u64::from(keep) << 63
        } else {
            root
        };
        // SAFETY: the tables have the monitor's slot, as all have.
        unsafe { x86::write_cr3(value) };
    }

    fn request(&self, cpus: u64) {
        apic::send_set(cpus, apic::REQUEST);
    }

    fn pause(&self) {
        patience::pause_for(|_| true);
    }

    fn pause_for(&self, cpu: usize) {
        patience::pause_for(|other| other as usize == cpu);
    }

    fn is_held(&self, cpu: usize) -> bool {
        patience::is_held(cpu)
    }

    fn guest_physical(&self, pa: u64) -> u64 {
        start::boot().guest_physical(pa)
    }

    fn is_memory(&self, pa: u64) -> bool {
        guest::ram(pa).is_some()
    }

    fn page(&self, at: u64) -> Option<usize> {
        let m = MEMORY.get();
        let page = (start::boot().arm_physical(at).wrapping_sub(m.ram) / FRAME) as usize;
        (page < m.shape.pages).then_some(page)
    }

    fn is_plain(&self, pa: u64, len: u64) -> bool {
        guest::is_plain(pa, len)
    }
}
