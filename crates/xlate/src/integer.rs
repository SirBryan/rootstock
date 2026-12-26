//! Integer arithmetic, logic, shifts, moves and selections on general registers.

use a64::{
    BitfieldOp, Extend, Inst, LogicOp, MinMaxOp, MovOp, Reg, SelOp, Shift as ArmShift, Size,
    UnaryOp,
};
use state::Flags;

use crate::asm::{Alu, Cc, Count, Gpr, Mem, RAX, RCX, RDX, Rm, Shift, Wide, Width};
use crate::emit::{Done, Emitter, Form, Test, Uncovered};

const fn width(sf: bool) -> Width {
    if sf { Width::B64 } else { Width::B32 }
}

const fn bits(width: Width) -> u8 {
    match width {
        Width::B8 => 8,
        Width::B16 => 16,
        Width::B32 => 32,
        Width::B64 => 64,
    }
}

/// A constant as an operand of 32 bits, whose sign the CPU extends to 64.
fn short(w: Width, value: u64) -> Option<i32> {
    match w {
        Width::B64 => i32::try_from(value as i64).ok(),
        _ => Some(value as i32),
    }
}

impl Emitter<'_> {
    /// The instructions of this module.
    pub(crate) fn integer(&mut self, inst: &Inst) -> Done {
        match *inst {
            Inst::Adr { rd, off } => {
                self.address_of(rd, i64::from(self.word()) * 4 + i64::from(off))
            }
            Inst::Adrp { rd, off } => {
                let mut to = ((i64::from(self.word()) * 4) & !0xfff) + off;
                // With the ADD that follows it is one address.
                if let Some(Inst::AddSubImm {
                    sf: true,
                    sub: false,
                    s: false,
                    rd: sum,
                    rn,
                    imm,
                }) = self.next()
                    && sum == rd
                    && rn == rd
                    && rd != Reg::ZR
                {
                    to += i64::from(imm);
                    self.fuse();
                }
                self.address_of(rd, to);
            }
            Inst::AddSubImm {
                sf,
                sub,
                s,
                rd,
                rn,
                imm,
            } => self.add_constant(width(sf), sub, s, rd, rn, imm as i32),
            Inst::AddSubReg {
                sf,
                sub,
                s,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let w = width(sf);
                if !sub && !s && shift == ArmShift::Lsl && amount <= 3 {
                    self.add_scaled(w, rd, rn, rm, amount);
                } else {
                    let m = self.shifted(w, rm, shift, amount);
                    self.add(w, sub, s, rd, rn, m);
                }
            }
            Inst::AddSubExt {
                sf,
                sub,
                s,
                rd,
                rn,
                rm,
                ext,
                amount,
            } => {
                let w = width(sf);
                let m = self.extended(w, rm, ext, amount);
                self.add(w, sub, s, rd, rn, m);
            }
            Inst::AddSubCarry {
                sf,
                sub,
                s,
                rd,
                rn,
                rm,
            } => self.add_carry(width(sf), sub, s, rd, rn, rm),
            Inst::LogicImm {
                sf,
                op,
                rd,
                rn,
                imm,
            } => self.logic_constant(width(sf), op, rd, rn, imm),
            Inst::LogicReg {
                sf,
                op,
                invert,
                rd,
                rn,
                rm,
                shift,
                amount,
            } => {
                let w = width(sf);
                let m = self.shifted(w, rm, shift, amount);
                self.logic(w, op, invert, rd, rn, m);
            }
            Inst::MovWide {
                sf,
                op,
                rd,
                imm,
                shift,
            } => self.move_wide(sf, op, rd, imm, shift),
            Inst::Bitfield {
                sf,
                op,
                rd,
                rn,
                immr,
                imms,
            } => match op {
                BitfieldOp::Bfm => self.insert_field(width(sf), rd, rn, immr, imms),
                BitfieldOp::Sbfm => self.extract_field(width(sf), true, rd, rn, immr, imms),
                BitfieldOp::Ubfm => self.extract_field(width(sf), false, rd, rn, immr, imms),
            },
            Inst::Extr {
                sf,
                rd,
                rn,
                rm,
                lsb,
            } => self.extract(width(sf), rd, rn, rm, lsb),
            Inst::ShiftReg { sf, op, rd, rn, rm } => {
                self.shift_by_register(width(sf), op, rd, rn, rm);
            }
            Inst::Div {
                sf,
                signed,
                rd,
                rn,
                rm,
            } => self.divide(width(sf), signed, rd, rn, rm),
            Inst::Crc32 {
                c: true,
                size,
                rd,
                rn,
                rm,
            } => {
                let w = match size {
                    Size::B => Width::B8,
                    Size::H => Width::B16,
                    Size::S => Width::B32,
                    Size::D | Size::Q => Width::B64,
                };
                self.copy(Width::B32, RAX, rn);
                let m = self.operand(rm, RCX);
                self.asm.crc32c(w, RAX, m);
                self.write(rd, RAX);
            }
            Inst::MulAdd {
                sf,
                sub,
                rd,
                rn,
                rm,
                ra,
            } => self.multiply_add(width(sf), sub, rd, rn, rm, ra),
            Inst::MulAddLong {
                signed,
                sub,
                rd,
                rn,
                rm,
                ra,
            } => {
                for (to, from) in [(RAX, rn), (RCX, rm)] {
                    let from = self.operand(from, to);
                    if signed {
                        self.asm.sign_extend(Width::B64, Width::B32, to, from);
                    } else {
                        self.asm.mov(Width::B32, to, from);
                    }
                }
                self.asm.imul(Width::B64, RAX, RCX);
                self.accumulate(Width::B64, sub, rd, ra);
            }
            Inst::MulHigh { signed, rd, rn, rm } => {
                if signed {
                    self.copy(Width::B64, RAX, rn);
                    let m = self.operand(rm, RCX);
                    self.asm.wide(Width::B64, Wide::Imul, m);
                    self.write(rd, RDX);
                } else {
                    self.copy(Width::B64, RDX, rn);
                    let m = self.operand(rm, RCX);
                    let to = self.dest(rd, RAX);
                    self.asm.mulx(to, RCX, m);
                    self.write(rd, to);
                }
            }
            Inst::Unary { sf, op, rd, rn } => self.unary(width(sf), op, rd, rn),
            Inst::MinMax { sf, op, rd, rn, rm } => {
                let m = self.read(rm, RCX);
                self.min_max(width(sf), op, rd, rn, m);
            }
            Inst::MinMaxImm {
                sf,
                op,
                rd,
                rn,
                imm,
            } => {
                self.asm.mov_imm(RCX, i64::from(imm) as u64);
                self.min_max(width(sf), op, rd, rn, RCX);
            }
            Inst::CondSel {
                sf,
                op,
                rd,
                rn,
                rm,
                cond,
            } => {
                let test = self.test(cond);
                self.select(width(sf), op, rd, rn, rm, test);
            }
            Inst::CondCmpReg {
                sf,
                sub,
                rn,
                rm,
                nzcv,
                cond,
            } => {
                let test = self.test(cond);
                self.compare_if(test, nzcv, |e| {
                    let m = e.operand(rm, RCX);
                    e.compare(width(sf), sub, rn, m);
                });
            }
            Inst::CondCmpImm {
                sf,
                sub,
                rn,
                imm,
                nzcv,
                cond,
            } => {
                let test = self.test(cond);
                self.compare_if(test, nzcv, |e| {
                    e.compare_constant(width(sf), sub, rn, i32::from(imm));
                });
            }
            _ => return Err(Uncovered),
        }
        Ok(())
    }

    fn address_of(&mut self, rd: Reg, add: i64) {
        let to = self.dest(rd, RAX);
        self.guest_address(to, add);
        self.write(rd, to);
    }

    // ------------------------------------------------------------------ second operands

    /// `rm` shifted, in `rcx` if it isn't as it is somewhere.
    fn shifted(&mut self, w: Width, rm: Reg, shift: ArmShift, amount: u8) -> Rm {
        let m = self.operand(rm, RCX);
        if amount == 0 || rm == Reg::ZR {
            return m;
        }
        let op = match shift {
            ArmShift::Ror => {
                self.asm.rorx(w, RCX, m, amount);
                return RCX.into();
            }
            ArmShift::Lsl => {
                if let (Rm::Reg(m), 1..=3) = (m, amount) {
                    self.asm.lea_scaled(w, RCX, m, amount);
                    return RCX.into();
                }
                Shift::Shl
            }
            ArmShift::Lsr => Shift::Shr,
            ArmShift::Asr => Shift::Sar,
        };
        self.asm.mov(w, RCX, m);
        self.asm.shift(w, op, RCX, amount);
        RCX.into()
    }

    /// `rm` extended to `w`, then shifted left by up to 4.
    fn extended(&mut self, w: Width, rm: Reg, ext: Extend, amount: u8) -> Rm {
        let m = self.operand(rm, RCX);
        let (from, signed) = match ext {
            Extend::Uxtb => (Width::B8, false),
            Extend::Uxth => (Width::B16, false),
            Extend::Uxtw => (Width::B32, false),
            Extend::Uxtx => (Width::B64, false),
            Extend::Sxtb => (Width::B8, true),
            Extend::Sxth => (Width::B16, true),
            Extend::Sxtw => (Width::B32, true),
            Extend::Sxtx => (Width::B64, true),
        };
        let whole = bits(from) >= bits(w);
        if whole && amount == 0 {
            return m;
        }
        let value = match m {
            Rm::Reg(home) if whole => home,
            _ => {
                if whole {
                    self.asm.mov(w, RCX, m);
                } else if signed {
                    self.asm.sign_extend(w, from, RCX, m);
                } else {
                    self.asm.zero_extend(from, RCX, m);
                }
                RCX
            }
        };
        match amount {
            0 => {}
            1..=3 => self.asm.lea_scaled(w, RCX, value, amount),
            _ => {
                self.asm.lea_scaled(w, RCX, value, 3);
                self.asm.lea_scaled(w, RCX, RCX, amount - 3);
            }
        }
        RCX.into()
    }

    // ------------------------------------------------------------------ addition

    /// `rd = rn op m`. `m` is not in `rax`.
    fn binary(&mut self, w: Width, op: Alu, rd: Reg, rn: Reg, m: Rm) {
        let mut to = self.dest(rd, RAX);
        if m == Rm::Reg(to) {
            let commutes = matches!(op, Alu::Add | Alu::And | Alu::Or | Alu::Xor | Alu::Adc);
            if commutes {
                let n = self.operand(rn, RAX);
                self.asm.alu(w, op, to, n);
                return self.write(rd, to);
            }
            to = RAX;
        }
        self.copy_to(w, to, rn);
        self.asm.alu(w, op, to, m);
        self.write(rd, to);
    }

    /// `to`, scratch or the destination's home, = the value.
    fn copy_to(&mut self, w: Width, to: Gpr, from: Reg) {
        let from = self.operand(from, to);
        // A copy of 32 bits to itself is one: it clears the upper half. All that follow here do.
        if from != Rm::Reg(to) {
            self.asm.mov(w, to, from);
        }
    }

    fn add(&mut self, w: Width, sub: bool, s: bool, rd: Reg, rn: Reg, m: Rm) {
        if s && rd == Reg::ZR {
            return self.compare(w, sub, rn, m);
        }
        if sub && !s && rn == Reg::ZR {
            let to = self.dest(rd, RAX);
            self.asm.mov(w, to, m);
            self.asm.neg(w, to);
            return self.write(rd, to);
        }
        let op = if sub { Alu::Sub } else { Alu::Add };
        if !s {
            if rd != Reg::ZR {
                self.binary(w, op, rd, rn, m);
            }
            return;
        }
        let mut to = self.dest(rd, RAX);
        if m == Rm::Reg(to) {
            to = RAX;
        }
        self.copy_to(w, to, rn);
        self.asm.alu(w, op, to, m);
        self.set_flags(if sub { Form::Borrow } else { Form::Carry });
        self.write(rd, to);
    }

    /// `rd = rn + (rm << amount)`, which leaves EFLAGS alone.
    fn add_scaled(&mut self, w: Width, rd: Reg, rn: Reg, rm: Reg, amount: u8) {
        if rd == Reg::ZR {
            return;
        }
        let to = self.dest(rd, RAX);
        let m = self.read(rm, RCX);
        if rn == Reg::ZR {
            self.asm.lea_scaled(w, to, m, amount);
        } else {
            let n = self.read(rn, RAX);
            self.asm.lea(w, to, Mem::indexed(n, m, amount, 0));
        }
        self.write(rd, to);
    }

    fn add_constant(&mut self, w: Width, sub: bool, s: bool, rd: Reg, rn: Reg, value: i32) {
        if s && rd == Reg::ZR {
            return self.compare_constant(w, sub, rn, value);
        }
        let to = self.dest(rd, RAX);
        if !s {
            let n = self.read(rn, RAX);
            if value == 0 {
                self.asm.mov(w, to, n);
            } else {
                let value = if sub { -value } else { value };
                self.asm.lea(w, to, Mem::at(n, value));
            }
            return self.write(rd, to);
        }
        self.copy_to(w, to, rn);
        if sub || value != 0 {
            // Adding is subtracting the negative, flag for flag, but for 0.
            let value = if sub { value } else { -value };
            self.asm.alu_imm(w, Alu::Sub, to, value);
            self.set_flags(Form::Borrow);
        } else {
            self.asm.mov(w, to, to);
            self.asm.test(w, to, to);
            self.set_flags(Form::Logic);
        }
        self.write(rd, to);
    }

    /// The flags of `rn - m` or `rn + m`.
    fn compare(&mut self, w: Width, sub: bool, rn: Reg, m: Rm) {
        if sub {
            let n = self.read(rn, RAX);
            self.asm.alu(w, Alu::Cmp, n, m);
            self.set_flags(Form::Borrow);
        } else {
            self.copy(w, RAX, rn);
            self.asm.alu(w, Alu::Add, RAX, m);
            self.set_flags(Form::Carry);
        }
    }

    fn compare_constant(&mut self, w: Width, sub: bool, rn: Reg, value: i32) {
        let n = self.operand(rn, RAX);
        if sub || value != 0 {
            let value = if sub { value } else { -value };
            self.asm.alu_imm(w, Alu::Cmp, n, value);
            self.set_flags(Form::Borrow);
        } else {
            self.asm.alu_imm(w, Alu::Cmp, n, 0);
            // A comparison with 0 leaves CF and OF clear, as AND does.
            self.set_flags(Form::Logic);
        }
    }

    fn add_carry(&mut self, w: Width, sub: bool, s: bool, rd: Reg, rn: Reg, rm: Reg) {
        // SBB takes a borrow, which is the inverse of ARM's carry.
        self.carry(sub);
        let m = self.operand(rm, RCX);
        let op = if sub { Alu::Sbb } else { Alu::Adc };
        let mut to = self.dest(rd, RAX);
        if m == Rm::Reg(to) {
            to = RAX;
        }
        self.copy_to(w, to, rn);
        self.asm.alu(w, op, to, m);
        if s {
            self.set_flags(if sub { Form::Borrow } else { Form::Carry });
        }
        self.write(rd, to);
    }

    // ------------------------------------------------------------------ logic

    fn logic_constant(&mut self, w: Width, op: LogicOp, rd: Reg, rn: Reg, value: u64) {
        if op == LogicOp::Orr && rn == Reg::ZR {
            let to = self.dest(rd, RAX);
            self.asm.mov_imm(to, value);
            return self.write(rd, to);
        }
        let s = op == LogicOp::Ands;
        let and = matches!(op, LogicOp::And | LogicOp::Ands);
        // Up to 31 bits, AND is the same in both widths, flags included.
        let w = if and && value <= 0x7fff_ffff {
            Width::B32
        } else {
            w
        };
        if s && rd == Reg::ZR {
            let n = self.operand(rn, RAX);
            if let Some(value) = short(w, value) {
                self.asm.test_imm(w, n, value);
            } else {
                self.asm.mov_imm(RCX, value);
                self.asm.test(w, n, RCX);
            }
            return self.set_flags(Form::Logic);
        }
        let to = self.dest(rd, RAX);
        self.copy_to(w, to, rn);
        let op = match op {
            LogicOp::And | LogicOp::Ands => Alu::And,
            LogicOp::Orr => Alu::Or,
            LogicOp::Eor => Alu::Xor,
        };
        if let Some(value) = short(w, value) {
            self.asm.alu_imm(w, op, to, value);
        } else {
            self.asm.mov_imm(RCX, value);
            self.asm.alu(w, op, to, RCX);
        }
        if s {
            self.set_flags(Form::Logic);
        }
        self.write(rd, to);
    }

    /// `m` is not in `rax`.
    fn logic(&mut self, w: Width, op: LogicOp, invert: bool, rd: Reg, rn: Reg, m: Rm) {
        let s = op == LogicOp::Ands;
        if rd == Reg::ZR && !s {
            return;
        }
        if op == LogicOp::Orr && rn == Reg::ZR {
            let to = self.dest(rd, RAX);
            self.asm.mov(w, to, m);
            if invert {
                self.asm.not(w, to);
            }
            return self.write(rd, to);
        }
        if invert && matches!(op, LogicOp::And | LogicOp::Ands) {
            if m != Rm::Reg(RCX) {
                self.asm.mov(w, RCX, m);
            }
            let n = self.operand(rn, RAX);
            let to = self.dest(rd, RAX);
            self.asm.andn(w, to, RCX, n);
            if s {
                self.set_flags(Form::Logic);
            }
            return self.write(rd, to);
        }
        let m = if invert {
            if m != Rm::Reg(RCX) {
                self.asm.mov(w, RCX, m);
            }
            self.asm.not(w, RCX);
            Rm::Reg(RCX)
        } else {
            m
        };
        if s && rd == Reg::ZR {
            let n = self.read(rn, RAX);
            self.asm.test(w, m, n);
            return self.set_flags(Form::Logic);
        }
        let op = match op {
            LogicOp::And | LogicOp::Ands => Alu::And,
            LogicOp::Orr => Alu::Or,
            LogicOp::Eor => Alu::Xor,
        };
        if !s {
            return self.binary(w, op, rd, rn, m);
        }
        let to = self.dest(rd, RAX);
        if m == Rm::Reg(to) {
            let n = self.operand(rn, RAX);
            self.asm.alu(w, op, to, n);
        } else {
            self.copy_to(w, to, rn);
            self.asm.alu(w, op, to, m);
        }
        self.set_flags(Form::Logic);
        self.write(rd, to);
    }

    /// With the MOVKs that follow, it is one constant.
    fn move_wide(&mut self, sf: bool, op: MovOp, rd: Reg, imm: u16, shift: u8) {
        let w = width(sf);
        let to = self.dest(rd, RAX);
        if op == MovOp::Movk {
            self.copy_to(w, to, rd);
            if !sf {
                self.asm.mov(w, to, to);
            }
            // Rotations bring its bits to the bottom and back, and leave EFLAGS alone.
            if shift != 0 {
                self.asm.rorx(w, to, to, shift);
            }
            self.asm.insert16(to, imm);
            if shift != 0 {
                self.asm.rorx(w, to, to, bits(w) - shift);
            }
            return self.write(rd, to);
        }
        let mut value = u64::from(imm) << shift;
        if op == MovOp::Movn {
            value = !value;
        }
        while let Some(Inst::MovWide {
            sf: same,
            op: MovOp::Movk,
            rd: again,
            imm,
            shift,
        }) = self.next()
            && (same, again) == (sf, rd)
        {
            value = value & !(0xffff << shift) | u64::from(imm) << shift;
            self.fuse();
        }
        if !sf {
            value &= 0xffff_ffff;
        }
        self.asm.mov_imm(to, value);
        self.write(rd, to);
    }

    // ------------------------------------------------------------------ fields and shifts

    /// SBFM and UBFM: bits `low..=high` of `rn` to the bottom, or the low bits up, with the sign or
    /// zeros around them.
    fn extract_field(&mut self, w: Width, signed: bool, rd: Reg, rn: Reg, r: u8, s: u8) {
        let to = self.dest(rd, RAX);
        let n = self.operand(rn, RAX);
        let size = bits(w);
        let right = if signed { Shift::Sar } else { Shift::Shr };
        let part = |length: u8| match length {
            8 => Some(Width::B8),
            16 => Some(Width::B16),
            32 => Some(Width::B32),
            _ => None,
        };
        // A field of `length` bits at `from` goes to `place`.
        let (length, from, place) = if s >= r {
            (s - r + 1, r, 0)
        } else {
            (s + 1, 0, size - r)
        };
        let extend = |e: &mut Self, part: Width, to: Gpr, from: Rm| {
            if signed {
                e.asm.sign_extend(w, part, to, from);
            } else {
                e.asm.zero_extend(part, to, from);
            }
        };
        if place == 0 && from + length == size {
            // A plain shift right, or a copy.
            self.asm.mov(w, to, n);
            if from != 0 {
                self.asm.shift(w, right, to, from);
            }
        } else if let (0, Some(part)) = (from, part(length)) {
            extend(self, part, to, n);
            if place != 0 {
                self.asm.shift(w, Shift::Shl, to, place);
            }
        } else if place != 0 && place + length == size {
            // A plain shift left.
            if let (Rm::Reg(n), 1..=3) = (n, place) {
                self.asm.lea_scaled(w, to, n, place);
            } else {
                self.asm.mov(w, to, n);
                self.asm.shift(w, Shift::Shl, to, place);
            }
        } else if !signed && place == 0 && length <= 31 {
            self.asm.mov(w, to, n);
            if from != 0 {
                self.asm.shift(w, Shift::Shr, to, from);
            }
            if let Some(part @ (Width::B8 | Width::B16)) = part(length) {
                self.asm.zero_extend(part, to, to);
            } else {
                self.asm
                    .alu_imm(Width::B32, Alu::And, to, (1i32 << length).wrapping_sub(1));
            }
        } else {
            // To the top, and down to its place.
            self.asm.mov(w, to, n);
            self.asm.shift(w, Shift::Shl, to, size - from - length);
            self.asm.shift(w, right, to, size - length - place);
        }
        self.write(rd, to);
    }

    /// BFM: a field of `rn` into `rd`, whose other bits stay.
    fn insert_field(&mut self, w: Width, rd: Reg, rn: Reg, r: u8, s: u8) {
        let size = bits(w);
        let (length, from, place) = if s >= r {
            (s - r + 1, r, 0)
        } else {
            (s + 1, 0, size - r)
        };
        let ones = u64::MAX >> (64 - length);
        self.copy(w, RAX, rn);
        if from != 0 {
            self.asm.shift(w, Shift::Shr, RAX, from);
        }
        if from + length != size {
            self.and_constant(w, RAX, ones);
        }
        if place != 0 {
            self.asm.shift(w, Shift::Shl, RAX, place);
        }
        self.copy(w, RDX, rd);
        self.and_constant(w, RDX, !(ones << place));
        let to = self.dest(rd, RAX);
        if to == RAX {
            self.asm.alu(w, Alu::Or, RAX, RDX);
        } else {
            self.asm.lea(w, to, Mem::indexed(RAX, RDX, 0, 0));
        }
        self.write(rd, to);
    }

    /// `register` is scratch, and not `rcx`.
    fn and_constant(&mut self, w: Width, register: Gpr, value: u64) {
        if let Some(value) = short(w, value) {
            self.asm.alu_imm(w, Alu::And, register, value);
        } else {
            self.asm.mov_imm(RCX, value);
            self.asm.alu(w, Alu::And, register, RCX);
        }
    }

    /// The bits of `rn:rm` from `lsb` on.
    fn extract(&mut self, w: Width, rd: Reg, rn: Reg, rm: Reg, lsb: u8) {
        let to = self.dest(rd, RAX);
        if rn == rm {
            let n = self.operand(rn, RAX);
            self.asm.rorx(w, to, n, lsb);
            return self.write(rd, to);
        }
        if lsb == 0 {
            let m = self.operand(rm, RAX);
            self.asm.mov(w, to, m);
            return self.write(rd, to);
        }
        let high = self.read(rn, RCX);
        self.copy(w, RAX, rm);
        self.asm.shift_pair(w, RAX, high, lsb);
        self.write(rd, RAX);
    }

    fn shift_by_register(&mut self, w: Width, op: ArmShift, rd: Reg, rn: Reg, rm: Reg) {
        let by = self.read(rm, RCX);
        let op = match op {
            ArmShift::Lsl => Shift::Shl,
            ArmShift::Lsr => Shift::Shr,
            ArmShift::Asr => Shift::Sar,
            ArmShift::Ror => {
                self.asm.mov(Width::B64, RCX, by);
                self.copy(w, RAX, rn);
                self.asm.shift_cl(w, Shift::Ror, RAX);
                return self.write(rd, RAX);
            }
        };
        let n = self.operand(rn, RAX);
        let to = self.dest(rd, RAX);
        self.asm.shift_by(w, op, to, n, by);
        self.write(rd, to);
    }

    // ------------------------------------------------------------------ multiplication and division

    fn multiply_add(&mut self, w: Width, sub: bool, rd: Reg, rn: Reg, rm: Reg, ra: Reg) {
        if ra == Reg::ZR && !sub {
            let to = self.dest(rd, RAX);
            let m = self.operand(rm, RCX);
            if m == Rm::Reg(to) {
                let n = self.operand(rn, RAX);
                self.asm.imul(w, to, n);
            } else {
                self.copy_to(w, to, rn);
                self.asm.imul(w, to, m);
            }
            return self.write(rd, to);
        }
        self.copy(w, RAX, rn);
        let m = self.operand(rm, RCX);
        self.asm.imul(w, RAX, m);
        self.accumulate(w, sub, rd, ra);
    }

    /// `rd = ra + rax`, or `ra - rax`.
    fn accumulate(&mut self, w: Width, sub: bool, rd: Reg, ra: Reg) {
        if ra == Reg::ZR {
            if sub {
                self.asm.neg(w, RAX);
            }
            return self.write(rd, RAX);
        }
        if sub {
            self.copy(w, RCX, ra);
            self.asm.alu(w, Alu::Sub, RCX, RAX);
            return self.write(rd, RCX);
        }
        if let Some(a) = self.home(ra) {
            let to = self.dest(rd, RAX);
            self.asm.lea(w, to, Mem::indexed(RAX, a, 0, 0));
            return self.write(rd, to);
        }
        let a = self.operand(ra, RCX);
        self.asm.alu(w, Alu::Add, RAX, a);
        self.write(rd, RAX);
    }

    /// x86 raises an exception for a divisor of 0, where ARM gives 0, and for the smallest integer
    /// divided by -1, where ARM gives it back.
    fn divide(&mut self, w: Width, signed: bool, rd: Reg, rn: Reg, rm: Reg) {
        self.copy(w, RCX, rm);
        self.copy(w, RAX, rn);
        let special = if signed {
            // -1, 0 and 1 are the ones from 0 to 2 here.
            self.asm.lea(w, RDX, Mem::at(RCX, 1));
            self.asm.alu_imm(w, Alu::Cmp, RDX, 2);
            self.asm.skip_if(Cc::Be)
        } else {
            self.asm.test(w, RCX, RCX);
            self.asm.skip_if(Cc::E)
        };
        if signed {
            self.asm.sign_to_rdx(w);
            self.asm.wide(w, Wide::Idiv, RCX);
        } else {
            self.asm.alu(Width::B32, Alu::Xor, RDX, RDX);
            self.asm.wide(w, Wide::Div, RCX);
        }
        let done = self.asm.skip();
        self.asm.land(special);
        // Multiplying does the same for all of them.
        self.asm.imul(w, RAX, RCX);
        self.asm.land(done);
        self.write(rd, RAX);
    }

    // ------------------------------------------------------------------ one operand

    fn unary(&mut self, w: Width, op: UnaryOp, rd: Reg, rn: Reg) {
        let count = match op {
            UnaryOp::Clz => Some(Count::LeadingZeros),
            UnaryOp::Ctz => Some(Count::TrailingZeros),
            UnaryOp::Cnt => Some(Count::Ones),
            _ => None,
        };
        let n = self.operand(rn, RAX);
        let to = self.dest(rd, RAX);
        if let Some(count) = count {
            self.asm.count(w, count, to, n);
            return self.write(rd, to);
        }
        match op {
            UnaryOp::Rev => {
                self.asm.mov(w, to, n);
                self.asm.bswap(w, to);
                return self.write(rd, to);
            }
            UnaryOp::Rev32 => {
                self.asm.mov(w, to, n);
                self.asm.bswap(w, to);
                if w == Width::B64 {
                    self.asm.rorx(w, to, to, 32);
                }
                return self.write(rd, to);
            }
            UnaryOp::Rbit => {
                // With the CLZ that follows it counts zeros from the bottom.
                if let Some(Inst::Unary {
                    sf,
                    op: UnaryOp::Clz,
                    rd: count,
                    rn: reversed,
                }) = self.next()
                    && width(sf) == w
                    && (count, reversed) == (rd, rd)
                    && rd != Reg::ZR
                {
                    self.fuse();
                    self.asm.count(w, Count::TrailingZeros, to, n);
                    return self.write(rd, to);
                }
                self.asm.mov(w, RAX, n);
                self.asm.bswap(w, RAX);
                for (mask, by) in [
                    (0x0f0f_0f0f_0f0f_0f0f, 4),
                    (0x3333_3333_3333_3333, 2),
                    (0x5555_5555_5555_5555, 1),
                ] {
                    self.swap_neighbours(w, mask, by);
                }
            }
            UnaryOp::Rev16 => {
                self.asm.mov(w, RAX, n);
                self.swap_neighbours(w, 0x00ff_00ff_00ff_00ff, 8);
            }
            UnaryOp::Cls => {
                self.asm.mov(w, RAX, n);
                self.asm.mov(w, RCX, RAX);
                self.asm.shift(w, Shift::Sar, RCX, 1);
                // Zeros from the top, as long as each bit is as the one above it; the first always is.
                self.asm.alu(w, Alu::Xor, RAX, RCX);
                self.asm.count(w, Count::LeadingZeros, RAX, RAX);
                self.asm.alu_imm(w, Alu::Sub, RAX, 1);
            }
            UnaryOp::Abs => {
                self.asm.mov(w, RCX, n);
                self.asm.mov(w, RAX, RCX);
                self.asm.neg(w, RAX);
                self.asm.cmov(w, Cc::S, RAX, RCX);
            }
            UnaryOp::Clz | UnaryOp::Ctz | UnaryOp::Cnt => {}
        }
        self.write(rd, RAX);
    }

    /// Exchanges the groups of `by` bits in `rax` that `mask` has with those above them.
    fn swap_neighbours(&mut self, w: Width, mask: u64, by: u8) {
        let mask = if w == Width::B64 {
            mask
        } else {
            mask & 0xffff_ffff
        };
        self.asm.mov_imm(RDX, mask);
        self.asm.mov(w, RCX, RAX);
        self.asm.shift(w, Shift::Shr, RCX, by);
        self.asm.alu(w, Alu::And, RCX, RDX);
        self.asm.alu(w, Alu::And, RAX, RDX);
        self.asm.shift(w, Shift::Shl, RAX, by);
        self.asm.alu(w, Alu::Or, RAX, RCX);
    }

    /// `m` may be `rcx`.
    fn min_max(&mut self, w: Width, op: MinMaxOp, rd: Reg, rn: Reg, m: Gpr) {
        self.copy(w, RAX, rn);
        self.asm.alu(w, Alu::Cmp, RAX, m);
        let other = match op {
            MinMaxOp::Smax => Cc::L,
            MinMaxOp::Umax => Cc::B,
            MinMaxOp::Smin => Cc::G,
            MinMaxOp::Umin => Cc::A,
        };
        self.asm.cmov(w, other, RAX, m);
        self.write(rd, RAX);
    }

    // ------------------------------------------------------------------ on a condition

    /// Nothing here overwrites EFLAGS.
    fn select(&mut self, w: Width, op: SelOp, rd: Reg, rn: Reg, rm: Reg, test: Test) {
        if rd == Reg::ZR {
            return;
        }
        // CSET and CSETM.
        if let (Reg::ZR, Reg::ZR, Test::One(cc), SelOp::Csinc) = (rn, rm, test, op) {
            self.asm.set(cc.not(), RAX);
            let to = self.dest(rd, RAX);
            self.asm.zero_extend(Width::B8, to, RAX);
            return self.write(rd, to);
        }
        // The value for when the condition doesn't hold, in `rcx` if it isn't somewhere.
        let mut other = self.operand(rm, RCX);
        match op {
            SelOp::Csel => {}
            SelOp::Csinc => {
                let m = self.read(rm, RCX);
                self.asm.lea(w, RCX, Mem::at(m, 1));
                other = RCX.into();
            }
            SelOp::Csinv | SelOp::Csneg => {
                self.asm.mov(w, RCX, other);
                self.asm.not(w, RCX);
                if op == SelOp::Csneg {
                    self.asm.lea(w, RCX, Mem::at(RCX, 1));
                }
                other = RCX.into();
            }
        }
        let mut to = self.dest(rd, RAX);
        if other == Rm::Reg(to) {
            to = RAX;
        }
        self.copy_to(w, to, rn);
        self.move_if(w, test.not(), to, other);
        if w == Width::B32 && test == Test::Always {
            self.asm.mov(w, to, to);
        }
        self.write(rd, to);
    }

    /// `to = from` if the test holds. EFLAGS stays.
    pub(crate) fn move_if(&mut self, w: Width, test: Test, to: Gpr, from: Rm) {
        match test {
            Test::Never => {}
            Test::Always => self.asm.mov(w, to, from),
            Test::One(cc) => self.asm.cmov(w, cc, to, from),
            Test::Either(a, b) => {
                self.asm.cmov(w, a, to, from);
                self.asm.cmov(w, b, to, from);
            }
            Test::Both(a, b) => {
                // A CMOV that doesn't move still clears the upper half, so one always runs.
                let not = self.asm.skip_if(a.not());
                self.asm.cmov(w, b, to, from);
                self.asm.land(not);
                if w == Width::B32 {
                    self.asm.mov(w, to, to);
                }
            }
        }
    }

    /// The flags of a comparison where the test holds, else these.
    fn compare_if(&mut self, test: Test, nzcv: u8, compare: impl Fn(&mut Self)) {
        let otherwise = u64::from(Flags::from_arm(u32::from(nzcv) << 28).0);
        let (first, second) = match test {
            Test::Always => {
                compare(self);
                return;
            }
            Test::Never => {
                self.asm.mov_imm(RAX, otherwise);
                self.asm.ax_to_flags();
                return self.set_flags(Form::Borrow);
            }
            Test::One(a) => (self.asm.skip_if(a.not()), None),
            Test::Both(a, b) => (self.asm.skip_if(a.not()), Some(self.asm.skip_if(b.not()))),
            Test::Either(a, b) => {
                let holds = self.asm.skip_if(a);
                let not = self.asm.skip_if(b.not());
                self.asm.land(holds);
                (not, None)
            }
        };
        compare(self);
        // Both ways end in one form.
        self.borrow_form();
        let done = self.asm.skip();
        self.asm.land(first);
        if let Some(second) = second {
            self.asm.land(second);
        }
        self.asm.mov_imm(RAX, otherwise);
        self.asm.ax_to_flags();
        self.asm.land(done);
        self.set_flags(Form::Borrow);
    }
}
