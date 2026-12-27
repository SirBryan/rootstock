//! A comparison and the ones behind it that CCMP and CCMN make if a condition holds.
//!
//! In front of a branch such a chain comes apart into its comparisons, each with a jump. Only code that wants NZCV itself makes it.

use alloc::vec::Vec;

use a64::{Cond, Inst};
use state::holds;
use unit::{Compared, Then};

use super::code::{Code, immediate};
use super::trace::{Compare, Do, Flags, How, Is, Sum, Trace, Two, Unknown, condition};
use crate::asm::{Cc, Gpr, Near, RAX, Short};
use crate::emit::saved;

/// CCMP or CCMN.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Link {
    /// What has to hold of the flags so far.
    cond: Cond,
    /// The flags if it doesn't.
    nzcv: u8,
    compare: Compare,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Chain {
    first: Compare,
    then: [Option<Link>; 2],
}

/// Where a chain goes on once a condition did not hold.
enum Other {
    /// With the comparison that has this number.
    To(usize),
    /// Nowhere: the flags are these.
    Over(u8),
}

/// Each of both, so none is the other's inverse, and [`not`] is of no use for them.
pub(super) const fn is_always(cond: Cond) -> bool {
    matches!(cond, Cond::Al | Cond::Nv)
}

pub(super) const fn not(cond: Cond) -> Cond {
    use Cond::{Al, Cc, Cs, Eq, Ge, Gt, Hi, Le, Ls, Lt, Mi, Ne, Nv, Pl, Vc, Vs};
    match cond {
        Eq => Ne,
        Ne => Eq,
        Cs => Cc,
        Cc => Cs,
        Mi => Pl,
        Pl => Mi,
        Vs => Vc,
        Vc => Vs,
        Hi => Ls,
        Ls => Hi,
        Ge => Lt,
        Lt => Ge,
        Gt => Le,
        Le => Gt,
        Al => Nv,
        Nv => Al,
    }
}

pub(super) const fn with(cond: Cond, nzcv: u8) -> bool {
    holds(cond as u8, (nzcv as u32) << 28)
}

impl Chain {
    pub(super) fn compares(&self) -> impl Iterator<Item = &Compare> {
        let then = self.then.iter().flatten();
        core::iter::once(&self.first).chain(then.map(|link| &link.compare))
    }

    pub(super) fn compares_mut(&mut self) -> impl Iterator<Item = &mut Compare> {
        let then = self.then.iter_mut().flatten();
        core::iter::once(&mut self.first).chain(then.map(|link| &mut link.compare))
    }

    fn links(&self) -> impl Iterator<Item = &Link> {
        self.then.iter().flatten()
    }

    /// The last one, and the flags that it has the condition for.
    fn split(&self) -> Option<(Flags, Link)> {
        Some(match self.then {
            [Some(link), None] => (Flags::Of(self.first), link),
            [Some(link), Some(last)] => {
                let first = Chain {
                    first: self.first,
                    then: [Some(link), None],
                };
                (Flags::Chain(first), last)
            }
            _ => return None,
        })
    }

    /// Where it goes on from the comparison in front of the link with this number, if the link's condition does not hold.
    fn other(&self, at: usize) -> Other {
        let mut links = self.links().enumerate().skip(at);
        let mut flags = links.next().map_or(0, |(_, link)| link.nzcv);
        for (at, link) in links {
            if with(link.cond, flags) {
                return Other::To(at + 1);
            }
            flags = link.nzcv;
        }
        Other::Over(flags)
    }

    pub(super) fn at(&self) -> unit::FlagsAt {
        let compared = |compare: Compare| Compared {
            how: compare.how.of_rows(),
            wide: compare.wide,
        };
        let then = self.then.map(|link| {
            link.map(|link| Then {
                cond: link.cond as u8,
                nzcv: link.nzcv,
                compared: compared(link.compare),
            })
        });
        unit::FlagsAt::Chain {
            first: compared(self.first),
            then,
        }
    }
}

impl Trace<'_> {
    /// CCMP and CCMN. An operand is a register or a number.
    pub(super) fn compare_if(&mut self, inst: Inst) -> Result<(), Unknown> {
        let (sf, sub, rn, b, nzcv, cond) = match inst {
            Inst::CondCmpReg {
                sf,
                sub,
                rn,
                rm,
                nzcv,
                cond,
            } => (sf, sub, rn, self.read(rm), nzcv, cond),
            Inst::CondCmpImm {
                sf,
                sub,
                rn,
                imm,
                nzcv,
                cond,
            } => (sf, sub, rn, Sum::number(imm.into()), nzcv, cond),
            _ => return Err(Unknown),
        };
        let compare = Compare {
            how: if sub { How::Sub } else { How::Add },
            wide: sf,
            a: self.read(rn),
            b,
        };
        let on = match self.flags {
            Flags::Chain(_) if !is_always(cond) => Is::On(Cc::E),
            flags => condition(flags, cond)?,
        };
        self.flags = match (on, self.flags) {
            (Is::Always, _) => Flags::Of(compare),
            (Is::Never, _) => Flags::Known(nzcv),
            (_, Flags::Of(first)) => {
                let first = self.simple(first)?;
                let compare = self.simple(compare)?;
                let link = Link {
                    cond,
                    nzcv,
                    compare,
                };
                Flags::Chain(Chain {
                    first,
                    then: [Some(link), None],
                })
            }
            (_, Flags::Chain(chain)) => {
                let compare = self.simple(compare)?;
                let mut link = Link {
                    cond,
                    nzcv,
                    compare,
                };
                if let [Some(first), None] = chain.then {
                    // It has to be known both ways round.
                    condition(Flags::Of(first.compare), cond)?;
                    Flags::Chain(Chain {
                        then: [Some(first), Some(link)],
                        ..chain
                    })
                } else {
                    let both = [Sum::number(1), Sum::ZERO];
                    let a = self.selected(self.flags, cond, false, both)?;
                    link.cond = Cond::Ne;
                    let first = Compare {
                        how: How::Sub,
                        wide: false,
                        a,
                        b: Sum::ZERO,
                    };
                    Flags::Chain(Chain {
                        first,
                        then: [Some(link), None],
                    })
                }
            }
            _ => return Err(Unknown),
        };
        self.op(Do::Flags(self.flags));
        Ok(())
    }

    /// A comparison that takes no register but those of its values, and `rax`, so that a jump may lead over it.
    fn simple(&mut self, mut compare: Compare) -> Result<Compare, Unknown> {
        for sum in [&compare.a, &compare.b] {
            if sum.of.is_none() && immediate(*sum, compare.wide).is_none() {
                return Err(Unknown);
            }
        }
        let Compare { a, b, .. } = compare;
        if let Some(value) = b.of
            && b.add != 0
            && (a.of.is_none() || a.add != 0)
        {
            compare.b = self.make(false, |out| Do::Two {
                op: Two::Add,
                wide: true,
                a: Sum::of(value),
                b: Sum::number(b.add),
                out,
            });
        }
        Ok(compare)
    }

    /// The first of these if a condition holds, and else the second.
    pub(super) fn selected(
        &mut self,
        flags: Flags,
        cond: Cond,
        wide: bool,
        [a, b]: [Sum; 2],
    ) -> Result<Sum, Unknown> {
        if let Flags::Chain(chain) = flags {
            let (before, last) = chain.split().ok_or(Unknown)?;
            let on = self.selected(Flags::Of(last.compare), cond, wide, [a, b])?;
            let other = if with(cond, last.nzcv) { a } else { b };
            return self.selected(before, last.cond, wide, [on, other]);
        }
        Ok(match condition(flags, cond)? {
            Is::Always => self.sized(a, wide),
            Is::Never => self.sized(b, wide),
            Is::On(_) if a == b => self.sized(a, wide),
            Is::On(cc) => self.make(!wide, |out| Do::Select {
                cc,
                flags,
                wide,
                a,
                b,
                out,
            }),
        })
    }

    /// Behind the operation that leaves the way if `cond` holds of a chain: if the last comparison was made then, the flags are its
    /// own, and the conditions of all are known.
    pub(super) fn stays(&mut self, chain: &Chain, cond: Cond) {
        let mut flags = Flags::Chain(*chain);
        let mut leaves = cond;
        while let Flags::Chain(chain) = flags {
            let Some((before, last)) = chain.split() else {
                return;
            };
            if !with(leaves, last.nzcv) {
                return;
            }
            let last_one = Flags::Of(last.compare);
            if self.flags == Flags::Chain(chain) {
                self.flags = last_one;
                self.op(Do::Flags(last_one));
            }
            if let Ok(Is::On(cc)) = condition(last_one, leaves) {
                self.learn(last_one, cc);
            }
            (flags, leaves) = (before, not(last.cond));
        }
        if let Ok(Is::On(cc)) = condition(flags, leaves) {
            self.learn(flags, cc);
        }
    }

    /// Whether a branch on it is known here.
    pub(super) fn knows(chain: &Chain, cond: Cond) -> Result<(), Unknown> {
        let (_, last) = chain.split().ok_or(Unknown)?;
        condition(Flags::Of(last.compare), cond).map(drop)
    }
}

/// What a chain's comparisons are for.
#[derive(Clone, Copy)]
enum For {
    /// To leave if this holds of the flags.
    Leave(Cond),
    /// The saved form in `rax`.
    Word,
}

impl Code<'_> {
    /// Makes the comparisons, and gives the jumps that leave.
    fn compare_all(&mut self, chain: &Chain, what: For) -> Vec<Near> {
        let mut keep = Vec::new();
        let sums = chain.compares().flat_map(|compare| [compare.a, compare.b]);
        for value in sums.filter_map(|sum| sum.of) {
            let host: Gpr = self.hold(value, &keep);
            keep.push(host);
        }
        let held = self.now.held;
        let (mut leave, mut stay) = (Vec::new(), Vec::new());
        // Those to a comparison, and those to the end with these flags.
        let mut to: Vec<(usize, Short)> = Vec::new();
        let mut over: Vec<(u8, Short)> = Vec::new();
        let links: Vec<Link> = chain.links().copied().collect();
        for (at, compare) in chain.compares().enumerate() {
            if at != 0 {
                for (_, jump) in to.extract_if(.., |to| to.0 == at) {
                    self.asm.land(jump);
                }
                self.now.lose_compared();
            }
            self.busy = false;
            let flags = Flags::Of(*compare);
            let Some(link) = links.get(at) else {
                match what {
                    For::Leave(cond) => match self.jump_on(flags, cond) {
                        Is::On(cc) => leave.push(self.one().jump_if(cc)),
                        Is::Always => leave.push(self.one().jump()),
                        Is::Never => {}
                    },
                    For::Word => self.word_of(*compare),
                }
                break;
            };
            let on = self.jump_on(flags, not(link.cond));
            let other = match (chain.other(at), what) {
                (Other::Over(flags), For::Leave(cond)) if with(cond, flags) => {
                    match on {
                        Is::On(cc) => leave.push(self.one().jump_if(cc)),
                        Is::Always => leave.push(self.one().jump()),
                        Is::Never => {}
                    }
                    continue;
                }
                (other, _) => other,
            };
            let jump = match on {
                Is::On(cc) => self.one().skip_if(cc),
                Is::Always => self.one().skip(),
                Is::Never => continue,
            };
            match (other, what) {
                (Other::To(next), _) => to.push((next, jump)),
                (Other::Over(_), For::Leave(_)) => stay.push(jump),
                (Other::Over(flags), For::Word) => over.push((flags, jump)),
            }
        }
        for (flags, jump) in over {
            let done = self.one().skip();
            self.asm.land(jump);
            self.one().mov_imm(RAX, saved(flags).into());
            stay.push(done);
        }
        for jump in stay {
            self.asm.land(jump);
        }
        self.now.lose_compared();
        // Whichever way it went, the registers have the same.
        self.fail_if(self.now.held != held);
        leave
    }

    /// Makes a comparison, and gives the condition for a jump. `Never` also stands for one that is not known, which a trace has
    /// seen to.
    fn jump_on(&mut self, flags: Flags, cond: Cond) -> Is {
        match condition(flags, cond) {
            Ok(Is::On(cc)) => Is::On(self.compare(flags, cc)),
            Ok(on) => on,
            Err(Unknown) => {
                self.fail_if(true);
                Is::Never
            }
        }
    }

    pub(super) fn leave_on(&mut self, chain: &Chain, cond: Cond, to: (u32, i64), op: usize) {
        let jumps = self.compare_all(chain, For::Leave(cond));
        self.leave_by(jumps, to, op);
    }

    /// `rax` = the saved form of a chain's flags.
    pub(super) fn word_of_chain(&mut self, chain: &Chain) {
        let leave = self.compare_all(chain, For::Word);
        debug_assert!(leave.is_empty(), "no way leads out");
    }
}
