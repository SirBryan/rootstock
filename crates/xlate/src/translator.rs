//! The translator as the runtime asks for it.

use a64::{Addr, Extend, Inst, Reg, Wb, decode};
use runtime::{Hints, Host, Peek, Reach, Translate, Undone};
use state::{Cpu, Plan, Vcpu};
use unit::{Ctx, Unit};

use crate::region::goes_on;
use crate::system::cleans_address;
use crate::{Buffers, Request, by_hand, soft, translate_with};

/// ARM instructions in a unit at most. A longer region ends in an exit to its rest.
pub(crate) const LIMIT: u32 = 512;
/// The bytes that making a unit, placing it and keeping it ask of an allocator at most, which gives them in powers of
/// two. Most of these requests can't be refused, so whoever has less makes room before it translates.
/// `tests/memory.rs` holds it.
pub const MOST_BYTES: usize = 5 << 19;

/// Translates for one machine's plan.
#[derive(Clone, Debug)]
pub struct Translator {
    plan: Plan,
    buffers: Buffers,
}

impl Translator {
    #[must_use]
    pub fn new(plan: Plan) -> Translator {
        Translator {
            plan,
            buffers: Buffers::default(),
        }
    }
}

impl Translate for Translator {
    fn translate(
        &mut self,
        words: &[u32],
        entry: u32,
        ctx: Ctx,
        hints: &Hints<'_>,
        peek: &mut dyn Peek,
        out: &mut Unit,
    ) -> bool {
        let request = Request {
            words,
            entry,
            ctx,
            tagged: hints.tagged,
            ends: hints.ends,
            ways: hints.ways,
            plan: &self.plan,
            limit: LIMIT,
        };
        translate_with(&mut self.buffers, &request, peek, out);
        true
    }

    fn goes_on(&self, word: u32, ctx: Ctx) -> bool {
        goes_on(word, ctx)
    }

    fn operate(&mut self, number: u16, cpu: &mut Cpu, word: u32) {
        let done = soft::operate(cpu, number, word);
        assert!(
            done,
            "a unit asks for Op({number}) of {word:#010x}, which is not there"
        );
    }

    fn access(
        &mut self,
        number: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), Undone> {
        if number == 0 {
            by_hand::access(vcpu, word, host)
        } else {
            Err(Undone::Unknown)
        }
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        reach(vcpu, &decode(word))
    }
}

/// [`Translate::reach`], for whoever has the instruction and no translator at hand.
#[must_use]
pub fn reach(vcpu: &Vcpu, inst: &Inst) -> Option<Reach> {
    if let Inst::Sys { op, rt } = *inst
        && cleans_address(op)
    {
        // Its code reads a byte there.
        return Some(Reach {
            va: register(&vcpu.cpu, rt),
            bytes: 1,
            read: true,
            write: false,
            user: false,
        });
    }
    let access = inst.access()?;
    Some(Reach {
        va: address(&vcpu.cpu, inst)?,
        bytes: access.bytes.into(),
        read: access.load,
        write: access.store,
        user: access.user,
    })
}

pub(crate) fn register(cpu: &Cpu, register: Reg) -> u64 {
    match register {
        Reg::SP => cpu.sp,
        _ => cpu.x.get(usize::from(register.0)).copied().unwrap_or(0),
    }
}

/// The register of an address as it is added.
pub(crate) const fn extended(index: u64, extend: Extend) -> u64 {
    match extend {
        Extend::Uxtw => index & 0xffff_ffff,
        Extend::Sxtw => index as i32 as u64,
        _ => index,
    }
}

/// The first address that an instruction accesses. `None`: it is not one that takes it from a register.
pub(crate) fn address(cpu: &Cpu, inst: &Inst) -> Option<u64> {
    let based = |rn: Reg, wb: Wb, off: i32| {
        let off = if wb == Wb::Post { 0 } else { off };
        register(cpu, rn).wrapping_add_signed(off.into())
    };
    Some(match *inst {
        Inst::Load { addr, .. }
        | Inst::Store { addr, .. }
        | Inst::VLoad { addr, .. }
        | Inst::VStore { addr, .. } => match addr {
            Addr::Imm { rn, wb, off } => based(rn, wb, off),
            Addr::Reg { rn, rm, ext, shift } => {
                let index = extended(register(cpu, rm), ext);
                register(cpu, rn).wrapping_add(index << shift)
            }
        },
        Inst::LoadPair { rn, wb, off, .. }
        | Inst::StorePair { rn, wb, off, .. }
        | Inst::VLoadPair { rn, wb, off, .. }
        | Inst::VStorePair { rn, wb, off, .. }
        | Inst::LoadAuth { rn, wb, off, .. } => based(rn, wb, off),
        _ => register(cpu, base(inst)?),
    })
}

/// The register that an instruction which accesses memory has its address from, or most of it.
pub(crate) fn base(inst: &Inst) -> Option<Reg> {
    Some(match *inst {
        Inst::Load { addr, .. }
        | Inst::Store { addr, .. }
        | Inst::VLoad { addr, .. }
        | Inst::VStore { addr, .. } => match addr {
            Addr::Imm { rn, .. } | Addr::Reg { rn, .. } => rn,
        },
        Inst::LoadPair { rn, .. }
        | Inst::StorePair { rn, .. }
        | Inst::VLoadPair { rn, .. }
        | Inst::VStorePair { rn, .. }
        | Inst::LoadAuth { rn, .. }
        | Inst::LoadEx { rn, .. }
        | Inst::StoreEx { rn, .. }
        | Inst::LoadExPair { rn, .. }
        | Inst::StoreExPair { rn, .. }
        | Inst::Cas { rn, .. }
        | Inst::CasPair { rn, .. }
        | Inst::Atomic { rn, .. }
        | Inst::VMulti { rn, .. }
        | Inst::VLane { rn, .. }
        | Inst::VLoadDup { rn, .. }
        | Inst::Load64 { rn, .. }
        | Inst::Store64 { rn, .. }
        | Inst::Store64Status { rn, .. } => rn,
        Inst::Sys { rt, .. } => rt,
        _ => return None,
    })
}
