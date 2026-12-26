//! What every emitter works with: the ARM registers' places, the flags, and the rows of the side table.
//!
//! An emitter turns one ARM instruction, or a few fused into one, into host code. It keeps to one
//! order: first all accesses to guest memory, then destinations, then write-back; so a fault finds the
//! state from before the instruction. Everything else about exact state is done here.
//!
//! **Flags** stay in EFLAGS from the instruction that sets them to the ones that read them, and
//! emitters need not care: when one turns out to overwrite flags that are still to be read, its code is
//! taken back, the flags are saved, and it is emitted again. Flags that are overwritten before anything
//! reads them are not kept, so an instruction that faults in between shows old ones.

use alloc::vec::Vec;
use core::mem::offset_of;

use a64::{Cond, Flow, Inst, Reg, V};
use state::{Cpu, Plan, Vcpu};
use unit::{Ctx, EntryPoint, Exit, FlagsAt, Home, MapId, RegisterMap, Reloc, Row, Stub, Unit};

use crate::asm::{Alu, Asm, Cc, Gpr, Mark, Mem, Near, RAX, RCX, RSP, Rm, Width, Xmm};
use crate::region::{Step, after, find};
use crate::soft;
use crate::vector::Zeros;

/// [`Row::commit`] of an instruction that may always be started again.
const NEVER: u16 = u16::MAX;

/// What EFLAGS says about NZCV.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// After a subtraction: CF is the inverse of C.
    Borrow,
    /// After an addition.
    Carry,
    /// After AND: C and V are 0, and so are CF and OF.
    Logic,
    /// After `ucomisd`, with the operands exchanged or not.
    Compare { swapped: bool },
}

/// How to tell from EFLAGS whether an ARM condition holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Test {
    Always,
    Never,
    One(Cc),
    Both(Cc, Cc),
    Either(Cc, Cc),
}

impl Test {
    pub(crate) fn not(self) -> Test {
        match self {
            Test::Always => Test::Never,
            Test::Never => Test::Always,
            Test::One(a) => Test::One(a.not()),
            Test::Both(a, b) => Test::Either(a.not(), b.not()),
            Test::Either(a, b) => Test::Both(a.not(), b.not()),
        }
    }
}

/// This instruction, in this form, is not translated here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Uncovered;

/// What an emitter returns.
pub(crate) type Done = Result<(), Uncovered>;

/// Where flags are at some point.
#[derive(Clone, Copy, Debug)]
struct Flags {
    /// In EFLAGS, like this.
    host: Option<Form>,
    /// In `Cpu.flags`. Neither: nothing reads them any more.
    saved: bool,
}

impl Flags {
    const SAVED: Flags = Flags {
        host: None,
        saved: true,
    };

    fn at(self) -> FlagsAt {
        match self.host {
            Some(form) if !self.saved => match form {
                Form::Borrow => FlagsAt::Borrow,
                Form::Carry => FlagsAt::Carry,
                Form::Logic => FlagsAt::Logic,
                Form::Compare { swapped } => FlagsAt::FpCompare { swapped },
            },
            _ => FlagsAt::Saved,
        }
    }
}

/// Everything to take back when an instruction is emitted again.
#[derive(Clone, Copy)]
struct Before {
    asm: Mark,
    flags: Flags,
    zeros: Zeros,
    relocs: usize,
    cold: usize,
    rows: usize,
}

/// Code for the end of the unit, off the way that is taken most.
#[derive(Clone, Copy, Debug)]
struct Cold {
    /// The jump or call that goes there.
    from: Near,
    to: Away,
    /// The instruction it belongs to.
    word: u32,
    /// Whether that instruction has changed something by then.
    changed: bool,
}

/// A way out of the unit.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Away {
    /// To an ARM word, counted from the request's first.
    Word(i64),
    /// To the ARM address in this register.
    Address(Gpr),
    /// To a stub that does the instruction, then back to what follows it in the unit. That is here.
    Through(Stub, u32),
}

pub(crate) struct Emitter<'a> {
    pub(crate) asm: Asm,
    pub(crate) plan: &'a Plan,
    pub(crate) ctx: Ctx,
    steps: &'a [Step],
    /// The step that is being emitted.
    at: usize,
    /// How many ARM instructions it has taken in.
    fused: u8,
    flags: Flags,
    /// What is known of the vector registers.
    pub(crate) zeros: Zeros,
    /// What the instruction overwrote of the flags before it set its own.
    lost: Option<u32>,
    /// It can't go on without the flags in memory.
    wants_saved: bool,
    /// Where the flags were as the row that is being written began, and how much of `cold` was there.
    row_flags: FlagsAt,
    row_cold: usize,
    /// Where the registers were then, and where they are now.
    row_map: MapId,
    map: MapId,
    /// The maps beside the plan's.
    maps: Vec<RegisterMap>,
    /// Where each step's code is, once it is there.
    places: Vec<Option<u32>>,
    /// Jumps to steps.
    jumps: Vec<(Near, usize)>,
    cold: Vec<Cold>,
    rows: Vec<Row>,
    relocs: Vec<Reloc>,
    exits: Vec<Exit>,
}

impl<'a> Emitter<'a> {
    pub(crate) fn new(plan: &'a Plan, ctx: Ctx, steps: &'a [Step]) -> Emitter<'a> {
        Emitter {
            asm: Asm::new(plan.vector_scratch()),
            plan,
            ctx,
            steps,
            at: 0,
            fused: 1,
            flags: Flags::SAVED,
            zeros: Zeros::default(),
            lost: None,
            wants_saved: false,
            row_flags: FlagsAt::Saved,
            row_cold: 0,
            row_map: MapId::PLAN,
            map: MapId::PLAN,
            maps: Vec::new(),
            places: alloc::vec![None; steps.len()],
            jumps: Vec::new(),
            cold: Vec::new(),
            rows: Vec::new(),
            relocs: Vec::new(),
            exits: Vec::new(),
        }
    }

    // ------------------------------------------------------------------ the unit

    /// Emits all of the region, and what is off its main way.
    pub(crate) fn run(mut self, emit: impl Fn(&mut Emitter<'a>, &Inst) -> Done, out: &mut Unit) {
        while self.at < self.steps.len() {
            let step = self.steps[self.at];
            if step.leader {
                self.zeros = Zeros::default();
                self.flags = Flags::SAVED;
            }
            self.instruction(&step, &emit);
            let last = self.steps[self.at + usize::from(self.fused) - 1];
            self.at += usize::from(self.fused);
            if after(last.word, &last.inst).next {
                self.fall_through(last);
            }
        }
        self.finish(out);
    }

    /// From the end of `last` to the next word, wherever its code is.
    fn fall_through(&mut self, last: Step) {
        let next = last.word + 1;
        let follows = self.steps.get(self.at).filter(|step| step.word == next);
        if follows.is_some_and(|step| !step.leader) {
            return;
        }
        if last.live != 0 {
            // `last` is done, so these rows start nothing again.
            self.save(last.word, 0);
        }
        if follows.is_none() {
            self.push_row(self.asm.position(), last.word, FlagsAt::Saved, 0);
            self.exit(next.into());
        }
    }

    fn instruction(&mut self, step: &Step, emit: impl Fn(&mut Emitter<'a>, &Inst) -> Done) {
        self.places[self.at] = Some(self.asm.position());
        let kept = step.live & !step.inst.defs().nzcv;
        let leaves = after(step.word, &step.inst);
        if kept != 0 && (!leaves.next || leaves.jump.is_some() || calls(&step.inst)) {
            // Whoever comes next expects them there. A branch can still read them from EFLAGS.
            self.save(step.word, 1);
        }
        let before = self.begin();
        let mut result = emit(self, &step.inst);
        let lost = self.lost.or(self.asm.flags_lost()).is_some();
        let spoiled = kept != 0 && lost && self.row_flags != FlagsAt::Saved;
        if result.is_ok() && (spoiled || self.wants_saved) {
            self.rewind(before);
            self.save(step.word, 1);
            self.begin();
            result = emit(self, &step.inst);
            debug_assert!(!self.wants_saved, "it has what it asked for: {step:?}");
        }
        if result.is_err() {
            self.rewind(before);
            self.begin();
            // The runtime reads the flags where the row says they are.
            self.stub(Stub::Undefined);
        }
        self.end(step.word);
    }

    /// Starts the row of an instruction.
    fn begin(&mut self) -> Before {
        self.fused = 1;
        self.lost = None;
        self.wants_saved = false;
        self.row_flags = self.flags.at();
        self.row_cold = self.cold.len();
        self.row_map = self.map;
        Before {
            asm: self.asm.begin(),
            flags: self.flags,
            zeros: self.zeros,
            relocs: self.relocs.len(),
            cold: self.cold.len(),
            rows: self.rows.len(),
        }
    }

    /// Takes back all since `before`. [`Emitter::begin`] comes next, or a row of another kind.
    fn rewind(&mut self, before: Before) {
        self.asm.rewind(before.asm);
        self.flags = before.flags;
        self.zeros = before.zeros;
        self.map = MapId::PLAN;
        self.relocs.truncate(before.relocs);
        self.cold.truncate(before.cold);
        self.rows.truncate(before.rows);
        let end = self.asm.position();
        self.jumps.retain(|(jump, _)| jump.end() <= end);
    }

    /// Writes the row of what was emitted since [`Emitter::begin`], if that is anything.
    fn end(&mut self, word: u32) {
        let start = self.asm.started();
        let lost = self.lost.or(self.asm.flags_lost());
        // With the flags in EFLAGS alone, overwriting them is a change like any other.
        let lost = lost.filter(|_| self.row_flags != FlagsAt::Saved);
        let changed = match (self.asm.changed(), lost) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let commit = changed.map_or(NEVER, |at| (at - start).min(u32::from(NEVER)) as u16);
        if self.asm.position() != start {
            self.push_mapped(start, word, self.row_flags, self.row_map, commit);
        }
        let end = self.asm.position();
        for cold in &mut self.cold[self.row_cold..] {
            if let Away::Through(_, back) = &mut cold.to {
                debug_assert!(self.fused == 1, "the runtime does one instruction");
                *back = end;
            }
        }
        if self.asm.flags_lost().is_some() {
            // Nobody reads them any more, or they are in memory too.
            self.flags.host = None;
        }
    }

    /// A row with every register where the plan has it.
    fn push_row(&mut self, host: u32, word: u32, flags: FlagsAt, commit: u16) {
        self.push_mapped(host, word, flags, MapId::PLAN, commit);
    }

    fn push_mapped(&mut self, host: u32, word: u32, flags: FlagsAt, map: MapId, commit: u16) {
        self.rows.push(Row {
            host,
            word,
            len: self.fused,
            flags,
            map,
            commit,
        });
    }

    fn exit(&mut self, word: i64) {
        let host = self.asm.exit();
        self.exits.push(Exit {
            host,
            target: word * 4,
        });
    }

    fn finish(mut self, out: &mut Unit) {
        self.fused = 1;
        for cold in core::mem::take(&mut self.cold) {
            let start = self.asm.position();
            let commit = if cold.changed { 0 } else { NEVER };
            self.push_row(start, cold.word, FlagsAt::Saved, commit);
            match cold.to {
                Away::Word(word) => self.exit(word),
                Away::Address(register) => self.look_up(register),
                Away::Through(stub, back) => {
                    self.stub(stub);
                    self.push_row(self.asm.position(), cold.word, FlagsAt::Saved, 0);
                    let jump = self.asm.jump();
                    self.asm.aim(jump, back);
                }
            }
            self.asm.aim(cold.from, start);
        }
        for (jump, step) in core::mem::take(&mut self.jumps) {
            let place = self.places[step];
            debug_assert!(place.is_some(), "a jump into a fused group");
            self.asm.aim(jump, place.unwrap_or_default());
        }
        for (step, place) in self.steps.iter().zip(&self.places) {
            if let (true, Some(host)) = (step.leader, *place) {
                out.entries.push(EntryPoint {
                    word: step.word,
                    host,
                });
            }
            match out.used.last_mut() {
                Some(range) if range.end == step.word => range.end += 1,
                _ => out.used.push(step.word..step.word + 1),
            }
        }
        out.code = self.asm.finish();
        out.side = self.rows;
        out.maps = self.maps;
        out.relocs = self.relocs;
        out.exits = self.exits;
    }

    // ------------------------------------------------------------------ fusing

    /// The instruction after those taken in so far, if nothing else leads to it.
    pub(crate) fn next(&self) -> Option<Inst> {
        let at = self.at + usize::from(self.fused);
        let step = self.steps.get(at)?;
        let follows = step.word == self.word() + u32::from(self.fused) && !step.leader;
        follows.then_some(step.inst)
    }

    /// Makes [`Emitter::next`] a part of this instruction.
    pub(crate) fn fuse(&mut self) {
        self.fused += 1;
    }

    /// This instruction's word.
    pub(crate) fn word(&self) -> u32 {
        self.steps[self.at].word
    }

    /// The flags that are read before they are written again after what was taken in so far.
    pub(crate) fn live_flags(&self) -> u8 {
        self.steps[self.at + usize::from(self.fused) - 1].live
    }

    // ------------------------------------------------------------------ registers

    /// An ARM register's place in the vCPU.
    fn slot(register: Reg) -> Mem {
        const _: () = assert!(offset_of!(Cpu, sp) == offset_of!(Cpu, x) + 31 * 8);
        Mem::state(offset_of!(Cpu, x) + 8 * usize::from(register.0))
    }

    /// The host register that holds an ARM one, if one does.
    pub(crate) fn home(&self, register: Reg) -> Option<Gpr> {
        match self.registers().x.get(usize::from(register.0)) {
            Some(Home::Reg(home)) => Some(Gpr(*home)),
            Some(Home::Slot) | None => None,
        }
    }

    fn registers(&self) -> &RegisterMap {
        self.map
            .index()
            .map_or(&self.plan.map, |index| &self.maps[index])
    }

    /// Frees host registers that hold ARM ones until [`Emitter::put_back`], for instructions that need
    /// more than the scratch ones. What is in them goes to its place in the vCPU, and a row of its own,
    /// which begins here, says so. Comes before anything else that an emitter does.
    pub(crate) fn displace(&mut self, registers: &[Gpr]) {
        let mut map = self.plan.map.clone();
        for (register, home) in (0..).map(Reg).zip(&mut map.x) {
            if let Home::Reg(host) = *home
                && registers.contains(&Gpr(host))
            {
                self.asm.store(Width::B64, Self::slot(register), Gpr(host));
                *home = Home::Slot;
            }
        }
        let word = self.word();
        self.end(word);
        let known = self.maps.iter().position(|known| *known == map);
        let index = known.unwrap_or_else(|| {
            self.maps.push(map);
            self.maps.len() - 1
        });
        self.map = MapId(index as u16 + 1);
        self.begin();
        self.asm.free(registers);
    }

    /// The registers go back to where the plan has them. All that is left of the instruction is to
    /// leave them alone.
    pub(crate) fn put_back(&mut self) {
        let displaced = core::mem::replace(&mut self.map, MapId::PLAN);
        let Some(index) = displaced.index() else {
            return;
        };
        for at in (0..32).map(Reg) {
            if self.maps[index].x[usize::from(at.0)] == Home::Slot
                && let Some(home) = self.home(at)
            {
                self.asm.mov(Width::B64, home, Self::slot(at));
            }
        }
    }

    /// The register's value as an operand: where it is, or in `scratch` for ZR, which is nowhere.
    pub(crate) fn operand(&mut self, register: Reg, scratch: Gpr) -> Rm {
        if register == Reg::ZR {
            self.asm.mov_imm(scratch, 0);
            return scratch.into();
        }
        self.home(register)
            .map_or(Rm::Mem(Self::slot(register)), Rm::Reg)
    }

    /// A host register with the value: its home, not to be written, or `scratch`.
    pub(crate) fn read(&mut self, register: Reg, scratch: Gpr) -> Gpr {
        match self.operand(register, scratch) {
            Rm::Reg(home) => home,
            Rm::Mem(slot) => {
                self.asm.mov(Width::B64, scratch, slot);
                scratch
            }
        }
    }

    /// `to`, which is no ARM register's home, = the value.
    pub(crate) fn copy(&mut self, width: Width, to: Gpr, register: Reg) {
        let from = self.operand(register, to);
        if from != Rm::Reg(to) {
            self.asm.mov(width, to, from);
        }
    }

    /// Where to put a new value: the register's home, or `scratch`. [`Emitter::write`] ends it.
    pub(crate) fn dest(&self, register: Reg, scratch: Gpr) -> Gpr {
        self.home(register).unwrap_or(scratch)
    }

    /// The register = all 64 bits of `from`.
    pub(crate) fn write(&mut self, register: Reg, from: Gpr) {
        if register == Reg::ZR {
            return;
        }
        match self.home(register) {
            Some(home) => self.asm.mov(Width::B64, home, from),
            None => self.asm.store(Width::B64, Self::slot(register), from),
        }
    }

    /// The place of a vector register in the vCPU.
    pub(crate) fn vector_slot(register: V) -> Mem {
        Mem::state(offset_of!(Cpu, v) + 16 * usize::from(register.0))
    }

    /// The host register that holds a vector register, if one does.
    pub(crate) fn vector_home(&self, register: V) -> Option<Xmm> {
        match self.plan.map.v[usize::from(register.0)] {
            Home::Reg(home) => Some(Xmm(home)),
            Home::Slot => None,
        }
    }

    // ------------------------------------------------------------------ flags

    /// EFLAGS now holds this instruction's NZCV. Called right after the host instruction that made
    /// them; what follows must leave them alone.
    pub(crate) fn set_flags(&mut self, form: Form) {
        self.lost = self.lost.or(self.asm.flags_lost());
        self.asm.keep_flags();
        self.flags = Flags {
            host: Some(form),
            saved: false,
        };
    }

    /// This instruction's NZCV is in `Cpu.flags`, in the saved form.
    pub(crate) fn flags_are_saved(&mut self) {
        self.lost = self.lost.or(self.asm.flags_lost());
        self.flags = Flags::SAVED;
    }

    /// Makes sure that NZCV is in `Cpu.flags`, or has the instruction emitted again when it is; then
    /// this is false, and what the emitter does meanwhile doesn't matter.
    pub(crate) fn have_saved(&mut self) -> bool {
        self.wants_saved |= !self.flags.saved;
        self.flags.saved
    }

    /// The test for a condition. Before any use of `rax`, which it may overwrite, and of EFLAGS.
    pub(crate) fn test(&mut self, cond: Cond) -> Test {
        if matches!(cond, Cond::Al | Cond::Nv) {
            return Test::Always;
        }
        let mut form = self.host_flags();
        if form == Form::Carry && matches!(cond, Cond::Hi | Cond::Ls) {
            self.asm.invert_carry();
            self.set_flags_from(Form::Borrow);
            form = Form::Borrow;
        }
        test(cond, form)
    }

    /// CF = C, or its inverse. The same rules as for [`Emitter::test`].
    pub(crate) fn carry(&mut self, inverse: bool) {
        let has = match self.sum_flags() {
            Some(Form::Borrow) => true,
            Some(_) => false,
            None => return,
        };
        if has != inverse {
            let other = if inverse { Form::Borrow } else { Form::Carry };
            self.asm.invert_carry();
            self.set_flags_from(other);
        }
    }

    /// C becomes its inverse and the others stay, which is another name for what EFLAGS holds.
    pub(crate) fn invert_c(&mut self) {
        let Some(form) = self.sum_flags() else {
            return;
        };
        // AND leaves CF and OF clear, as a subtraction does that sets C and not V.
        self.set_flags(if form == Form::Borrow {
            Form::Carry
        } else {
            Form::Borrow
        });
    }

    /// NZCV in EFLAGS as an instruction of integers leaves them. `None`: the instruction is emitted
    /// again, as with [`Emitter::have_saved`].
    fn sum_flags(&mut self) -> Option<Form> {
        if let Some(Form::Compare { .. }) = self.flags.host {
            if !self.have_saved() {
                return None;
            }
            // EFLAGS still have the comparison's own form, in which CF is something else.
            self.flags.host = None;
        }
        Some(self.host_flags())
    }

    /// The flags this instruction has just set, in the form a subtraction leaves.
    pub(crate) fn borrow_form(&mut self) {
        match self.flags.host {
            Some(Form::Carry) => self.asm.invert_carry(),
            Some(Form::Logic) => self.asm.set_carry(),
            Some(Form::Borrow | Form::Compare { .. }) | None => return,
        }
        self.set_flags(Form::Borrow);
    }

    /// NZCV in EFLAGS, from memory if they aren't there.
    fn host_flags(&mut self) -> Form {
        if let Some(form) = self.flags.host {
            return form;
        }
        self.asm
            .mov(Width::B32, RAX, Mem::state(offset_of!(Cpu, flags)));
        self.asm.ax_to_flags();
        self.set_flags_from(Form::Borrow);
        Form::Borrow
    }

    /// The same flags in another form.
    fn set_flags_from(&mut self, form: Form) {
        let saved = self.flags.saved;
        self.set_flags(form);
        self.flags.saved = saved;
    }

    /// Sees to it that the flags are in `Cpu.flags`, in a row of its own if they aren't yet. `word` is
    /// the instruction whose code comes next, with a `commit` of 1, or the one before, with 0.
    fn save(&mut self, word: u32, commit: u16) {
        if self.flags.saved {
            return;
        }
        let at = self.flags.at();
        // Without a form nobody reads them any more, and old ones do.
        let Some(form) = self.flags.host.replace(Form::Borrow) else {
            self.flags = Flags::SAVED;
            return;
        };
        let start = self.asm.position();
        match form {
            Form::Borrow => {}
            Form::Carry => self.asm.invert_carry(),
            Form::Logic => self.asm.set_carry(),
            Form::Compare { swapped } => {
                self.compared_to_ax(swapped);
                self.flags.host = Some(form);
            }
        }
        if !matches!(form, Form::Compare { .. }) {
            self.asm.flags_to_ax();
        }
        self.asm
            .store(Width::B32, Mem::state(offset_of!(Cpu, flags)), RAX);
        self.flags.saved = true;
        self.push_row(start, word, at, commit);
    }

    /// `ax` = the saved form of a comparison of floating-point numbers.
    pub(crate) fn compared_to_ax(&mut self, swapped: bool) {
        const N: u32 = 1 << 31;
        const Z: u32 = 1 << 30;
        const C: u32 = 1 << 29;
        const V: u32 = 1 << 28;
        let saved = |nzcv| u64::from(state::Flags::from_arm(nzcv).0);
        let (below, above) = if swapped { (C, N) } else { (N, C) };
        self.asm.mov_imm(RAX, saved(above));
        // Unordered sets all three, so it comes last.
        for (on, nzcv) in [(Cc::B, below), (Cc::E, Z | C), (Cc::P, C | V)] {
            self.asm.mov_imm(RCX, saved(nzcv));
            self.asm.cmov(Width::B32, on, RAX, RCX);
        }
    }

    // ------------------------------------------------------------------ ways on

    /// Goes to an ARM word if `test` holds. Flags are where that word expects them.
    pub(crate) fn go_if(&mut self, test: Test, word: i64) {
        match test {
            Test::Never => {}
            Test::Always => {
                let jump = self.asm.jump();
                self.go(jump, word);
            }
            Test::One(cc) => {
                let jump = self.asm.jump_if(cc);
                self.go(jump, word);
            }
            Test::Either(a, b) => {
                for cc in [a, b] {
                    let jump = self.asm.jump_if(cc);
                    self.go(jump, word);
                }
            }
            Test::Both(a, b) => {
                let not = self.asm.skip_if(a.not());
                let jump = self.asm.jump_if(b);
                self.go(jump, word);
                self.asm.land(not);
            }
        }
    }

    /// Lets a jump lead to an ARM word, in this unit or not.
    fn go(&mut self, jump: Near, word: i64) {
        match find(self.steps, word) {
            // A step that is a part of a fused one has no code of its own, but then it is no leader.
            Some(step) if self.steps[step].leader => self.jumps.push((jump, step)),
            _ => self.leave(jump, Away::Word(word), false),
        }
    }

    /// Lets a jump or a call lead out of the unit. `changed`: the instruction has done something by
    /// then that must not be done again.
    pub(crate) fn leave(&mut self, from: Near, to: Away, changed: bool) {
        self.cold.push(Cold {
            from,
            to,
            word: self.word(),
            changed,
        });
    }

    /// Has the runtime do the instruction if `cc` holds, which must not have changed anything yet. A
    /// destination gets the same zeros from it as from the code here.
    pub(crate) fn rare_if(&mut self, cc: Cc) {
        let jump = self.asm.jump_if(cc);
        self.leave(jump, Away::Through(self.operation(), 0), false);
    }

    /// The same for an instruction that accesses memory: all of it is done by hand.
    pub(crate) fn by_hand_if(&mut self, cc: Cc) {
        let jump = self.asm.jump_if(cc);
        self.leave(jump, Away::Through(Stub::Mem(0), 0), false);
    }

    /// Has the runtime do the instruction. The flags it sets, if it does, are then in `Cpu.flags`.
    pub(crate) fn operate(&mut self) {
        self.stub(self.operation());
    }

    fn operation(&self) -> Stub {
        let tags = self.ctx.has(Ctx::TBI);
        Stub::Op(if tags { soft::TAGS } else { 0 })
    }

    /// Goes to the code of the ARM address in `register`, or to the runtime for it.
    pub(crate) fn look_up(&mut self, register: Gpr) {
        let (table, mask) = if self.ctx.has(Ctx::EL1) {
            (
                offset_of!(Vcpu, private) + offset_of!(state::Private, lookup),
                offset_of!(Vcpu, private) + offset_of!(state::Private, lookup_mask),
            )
        } else {
            (
                offset_of!(Vcpu, shown) + offset_of!(state::Shown, lookup),
                offset_of!(Vcpu, shown) + offset_of!(state::Shown, lookup_mask),
            )
        };
        let [entry, ..] = self.plan.vector_scratch().map(Xmm);
        self.asm.mov(Width::B64, RAX, register);
        self.asm.lea_scaled(Width::B64, RCX, RAX, 2);
        self.asm.alu(Width::B64, Alu::And, RCX, Mem::state(mask));
        self.asm.alu(Width::B64, Alu::Add, RCX, Mem::state(table));
        // Both halves in one access: another vCPU may be writing the entry.
        self.asm.vector_load(entry, Mem::at(RCX, 0));
        self.asm.low_half(RCX, entry);
        self.asm.alu(Width::B64, Alu::Cmp, RCX, RAX);
        let other = self.asm.skip_if(Cc::Ne);
        self.asm.high_half(RCX, entry);
        self.asm.jump_to(RCX);
        self.asm.land(other);
        let miss = self.asm.jump();
        self.relocs.push(Reloc::Stub {
            at: Asm::displacement(miss),
            id: Stub::Lookup,
        });
    }

    /// Calls the runtime.
    pub(crate) fn stub(&mut self, id: Stub) {
        // It may change any register.
        self.zeros = Zeros::default();
        let call = self.asm.call();
        if matches!(
            id,
            Stub::SysRead | Stub::SysWrite | Stub::Op(_) | Stub::Mem(_)
        ) {
            // It goes on behind the call, and what it did is not to be done twice.
            self.asm.changed_elsewhere();
        }
        self.relocs.push(Reloc::Stub {
            at: Asm::displacement(call),
            id,
        });
    }

    /// `to` = the address of the request's first word, plus `add` bytes.
    pub(crate) fn guest_address(&mut self, to: Gpr, add: i64) {
        let at = self.asm.mov_imm64(to, 0);
        self.relocs.push(Reloc::GuestPc { at, add });
    }

    /// Behind a call, where the function comes back to: takes the ARM address off the return stack. What
    /// an emitter does for a call ends with this.
    pub(crate) fn come_back(&mut self) {
        let word = self.word();
        self.end(word);
        let start = self.asm.position();
        self.asm.lea(Width::B64, RSP, Mem::at(RSP, 8));
        self.push_row(start, word, FlagsAt::Saved, 0);
        self.begin();
    }
}

/// Whether it is a call.
fn calls(inst: &Inst) -> bool {
    matches!(inst.flow(), Flow::Call(_) | Flow::CallReg)
}

/// Which test on EFLAGS in this form says that `cond` holds.
fn test(cond: Cond, form: Form) -> Test {
    use Cc::{A, Ae, B, Be, E, G, Ge, Np, O, P, S};
    use Test::{Both, Either, One};
    const POSITIVE: [Cond; 8] = [
        Cond::Eq,
        Cond::Cs,
        Cond::Mi,
        Cond::Vs,
        Cond::Hi,
        Cond::Ge,
        Cond::Gt,
        Cond::Al,
    ];
    let positive = POSITIVE[cond as usize / 2];
    let test = match (positive, form) {
        (Cond::Eq, Form::Compare { .. }) => Both(E, Np),
        (Cond::Vs, Form::Compare { .. }) => One(P),
        // Less is N, equal Z and C, greater C, unordered C and V.
        (Cond::Cs, Form::Compare { swapped: false }) => Either(Ae, P),
        (Cond::Cs, Form::Compare { swapped: true }) => One(Be),
        (Cond::Mi, Form::Compare { swapped: false }) => Both(B, Np),
        (Cond::Mi, Form::Compare { swapped: true }) => One(A),
        (Cond::Hi, Form::Compare { swapped: false }) => Either(A, P),
        (Cond::Hi, Form::Compare { swapped: true }) => One(B),
        (Cond::Ge, Form::Compare { swapped: false }) => One(Ae),
        (Cond::Ge, Form::Compare { swapped: true }) => Both(Be, Np),
        (Cond::Gt, Form::Compare { swapped: false }) => One(A),
        (Cond::Gt, Form::Compare { swapped: true }) => Both(B, Np),

        (Cond::Eq, _) => One(E),
        (Cond::Mi, _) => One(S),
        (Cond::Vs | Cond::Cs | Cond::Hi, Form::Logic) => Test::Never,
        (Cond::Vs, _) => One(O),
        (Cond::Cs, Form::Borrow) => One(Ae),
        (Cond::Cs, _) => One(B),
        // `Emitter::test` has brought them into this form.
        (Cond::Hi, _) => One(A),
        (Cond::Ge, _) => One(Ge),
        (Cond::Gt, _) => One(G),
        _ => return Test::Always,
    };
    if cond == positive { test } else { test.not() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NZCV of what x86's flags in this form stand for, by `state`'s word.
    fn nzcv(form: Form, eflags: u64) -> u32 {
        let flags = Flags {
            host: Some(form),
            saved: false,
        };
        state::to_arm(flags.at(), state::Flags::CLEAR, eflags) >> 28
    }

    fn arm_holds(cond: Cond, nzcv: u32) -> bool {
        let [n, z, c, v] = [3, 2, 1, 0].map(|bit| nzcv >> bit & 1 != 0);
        let holds = match cond as u32 / 2 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            6 => n == v && !z,
            _ => return true,
        };
        holds != (cond as u32 % 2 == 1)
    }

    fn cpu_holds(cc: Cc, eflags: u64) -> bool {
        let [cf, pf, zf, sf, of] = [0, 2, 6, 7, 11].map(|bit| eflags >> bit & 1 != 0);
        let holds = match cc as u32 / 2 {
            0 => of,
            1 => cf,
            2 => zf,
            3 => cf || zf,
            4 => sf,
            5 => pf,
            6 => sf != of,
            _ => sf != of || zf,
        };
        holds != (cc as u32 % 2 == 1)
    }

    fn test_holds(test: Test, eflags: u64) -> bool {
        match test {
            Test::Always => true,
            Test::Never => false,
            Test::One(a) => cpu_holds(a, eflags),
            Test::Both(a, b) => cpu_holds(a, eflags) && cpu_holds(b, eflags),
            Test::Either(a, b) => cpu_holds(a, eflags) || cpu_holds(b, eflags),
        }
    }

    const CONDITIONS: [Cond; 14] = [
        Cond::Eq,
        Cond::Ne,
        Cond::Cs,
        Cond::Cc,
        Cond::Mi,
        Cond::Pl,
        Cond::Vs,
        Cond::Vc,
        Cond::Hi,
        Cond::Ls,
        Cond::Ge,
        Cond::Lt,
        Cond::Gt,
        Cond::Le,
    ];
    const CF: u64 = 1 << 0;
    const PF: u64 = 1 << 2;
    const ZF: u64 = 1 << 6;
    const SF: u64 = 1 << 7;
    const OF: u64 = 1 << 11;

    fn check(form: Form, values: &[u64], conditions: impl Fn(Cond) -> bool) {
        for &eflags in values {
            for cond in CONDITIONS.into_iter().filter(|&cond| conditions(cond)) {
                let arm = arm_holds(cond, nzcv(form, eflags));
                let test = test(cond, form);
                assert_eq!(
                    test_holds(test, eflags),
                    arm,
                    "{cond:?} {form:?} {eflags:#x}"
                );
                assert_eq!(
                    test_holds(test.not(), eflags),
                    !arm,
                    "not {cond:?} {form:?}"
                );
            }
        }
    }

    #[test]
    fn a_test_on_eflags_says_what_the_condition_says() {
        let all: Vec<u64> = (0..16)
            .map(|n: u32| {
                let bits = [CF, ZF, SF, OF].into_iter().zip(0..);
                bits.filter(|(_, bit)| n >> bit & 1 != 0)
                    .map(|(flag, _)| flag)
                    .sum()
            })
            .collect();
        check(Form::Borrow, &all, |_| true);
        // `Emitter::test` inverts the carry for the other two.
        check(Form::Carry, &all, |c| !matches!(c, Cond::Hi | Cond::Ls));
        // AND leaves CF and OF clear.
        check(Form::Logic, &[0, ZF, SF], |_| true);
        for swapped in [false, true] {
            let form = Form::Compare { swapped };
            check(form, &[0, CF, ZF, ZF | PF | CF], |_| true);
        }
    }
}
