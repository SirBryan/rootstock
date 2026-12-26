//! A translator of a few instructions. It stands in for the real one in this crate's tests and, until
//! that is there, in the program.

use runtime::{Host, Reach, Translate};
use state::{BIAS, Cpu, Flags, Plan, Vcpu};
use unit::{Ctx, EntryPoint, Exit, FlagsAt, Home, JMP, MapId, Reloc, Row, Stub, Unit};

/// Knows ADD of an immediate, MOVZ, LDR and STR of an X register without an offset, B, SVC, HVC, BRK,
/// MRS, IC IVAU, DSB and ISB; LDRH, by `Stub::Mem`; and SUBS of 0, by `Stub::Op`. Only MOVZ takes the
/// registers that the plan leaves in memory. All else is undefined.
pub struct Small(pub Plan);

/// The host code of an instruction.
#[derive(Default)]
struct Piece {
    before: Vec<u8>,
    stub: Option<Stub>,
    after: Vec<u8>,
    /// The unit ends here, and goes on at the word this far from it.
    to: Option<i32>,
}

/// The numbers of the rare instructions.
const SUBS: u16 = 1;
const LDRH: u16 = 2;

const LDR_WORD: u32 = 0x3e5;
const STR_WORD: u32 = 0x3e4;

const NOP: u8 = 0x90;
const RAX: u8 = 0;

/// `opcode` with `register`, and with the register `rm` or, for `memory`, what it points at.
fn operation(memory: bool, opcode: u8, register: u8, rm: u8) -> Vec<u8> {
    let rex = 0x48 | register >> 3 << 2 | rm >> 3;
    let operands = (register & 7) << 3 | rm & 7;
    if memory {
        vec![rex, opcode, 0x40 | operands, 0]
    } else {
        vec![rex, opcode, 0xc0 | operands]
    }
}

/// `mov to, from`
fn mov(to: u8, from: u8) -> Vec<u8> {
    operation(false, 0x89, from, to)
}

impl Small {
    fn home(&self, register: u32) -> Option<u8> {
        match self.0.map.x[(register & 31) as usize] {
            // The others need more than ModRM.
            Home::Reg(home) if home & 7 != 4 => Some(home),
            _ => None,
        }
    }

    /// `None`: undefined.
    fn piece(&self, word: u32) -> Option<Piece> {
        let then = |stub, to| {
            Some(Piece {
                stub: Some(stub),
                to,
                ..Piece::default()
            })
        };
        let before = |before| {
            Some(Piece {
                before,
                ..Piece::default()
            })
        };
        match word >> 22 {
            0x244 => {
                let (d, n) = (self.home(word)?, self.home(word >> 5)?);
                // mov eax, immediate; lea d, [n + rax]
                let mut code = vec![0xb8];
                code.extend((word >> 10 & 0xfff).to_le_bytes());
                let rex = 0x48 | d >> 3 << 2 | n >> 3;
                code.extend([rex, 0x8d, 0x44 | (d & 7) << 3, n & 7, 0]);
                return before(code);
            }
            LDR_WORD | STR_WORD => {
                let opcode = if word >> 22 == LDR_WORD { 0x8b } else { 0x89 };
                let (t, n) = (self.home(word)?, self.home(word >> 5)?);
                return before(operation(true, opcode, t, n));
            }
            0x1e5 => return then(Stub::Mem(LDRH), None),
            0x3c4 => return then(Stub::Op(SUBS), None),
            _ => {}
        }
        if word >> 23 == 0x1a5 && word & 31 != 31 {
            let value = u64::from(word >> 5 & 0xffff) << (16 * (word >> 21 & 3));
            // mov rax, value; mov d, rax
            let mut code = vec![0x48, 0xb8];
            code.extend(value.to_le_bytes());
            match self.0.map.x[(word & 31) as usize] {
                Home::Reg(home) => code.extend(mov(home, RAX)),
                Home::Slot => {
                    code.extend([0x48, 0x89, 0x85]);
                    code.extend(((word as i32 & 31) * 8 - BIAS as i32).to_le_bytes());
                }
            }
            return before(code);
        }
        if word >> 26 == 5 {
            return Some(Piece {
                to: Some((word << 6).cast_signed() >> 6),
                ..Piece::default()
            });
        }
        if word >> 20 == 0xd53 {
            return Some(Piece {
                stub: Some(Stub::SysRead),
                after: mov(self.home(word)?, RAX),
                ..Piece::default()
            });
        }
        if word & !31 == 0xd50b_7520 {
            return Some(Piece {
                before: mov(RAX, self.home(word)?),
                stub: Some(Stub::Ic),
                to: Some(1),
                ..Piece::default()
            });
        }
        match (word, word & 0xffe0_001f) {
            (0xd503_3b9f, _) => then(Stub::DsbIsh, Some(1)),
            (0xd503_3fdf, _) => then(Stub::Isb, Some(1)),
            (_, 0xd400_0001) => then(Stub::Svc, Some(1)),
            (_, 0xd400_0002) => then(Stub::Hvc, Some(1)),
            (_, 0xd420_0000) => then(Stub::Brk, Some(1)),
            _ => None,
        }
    }
}

impl Translate for Small {
    fn translate(&mut self, words: &[u32], _: u64, entry: u32, _: Ctx, out: &mut Unit) -> bool {
        out.entries.push(EntryPoint {
            word: entry,
            host: 0,
        });
        let mut at = entry;
        let mut to = None;
        while to.is_none()
            && let Some(&word) = words.get(at as usize)
        {
            let piece = self.piece(word).unwrap_or(Piece {
                stub: Some(Stub::Undefined),
                to: Some(1),
                ..Piece::default()
            });
            // What has a stub, or no code at all, can still be started again at the byte behind.
            let calls = piece.stub.is_some() || piece.before.is_empty();
            out.side.push(Row {
                host: out.code.len() as u32,
                word: at,
                len: 1,
                flags: FlagsAt::Saved,
                map: MapId::PLAN,
                commit: piece.before.len() as u16 + u16::from(calls),
            });
            out.code.extend(piece.before);
            if let Some(id) = piece.stub {
                out.code.push(0xe8);
                out.relocs.push(Reloc::Stub {
                    at: out.code.len() as u32,
                    id,
                });
                out.code.extend([0; 4]);
            }
            out.code.extend(piece.after);
            // No row is empty.
            out.code.push(NOP);
            to = piece.to.map(|to| at as i32 + to);
            at += 1;
        }
        while out.code.len() % 4 != 3 {
            out.code.push(NOP);
        }
        out.exits.push(Exit {
            host: out.code.len() as u32,
            target: i64::from(to.unwrap_or(at as i32)) * 4,
        });
        out.code.extend([JMP, 0, 0, 0, 0]);
        out.used.push(entry..at);
        true
    }

    fn operate(&mut self, _: u16, cpu: &mut Cpu, word: u32) {
        let value = cpu.x[(word >> 5 & 31) as usize];
        cpu.x[(word & 31) as usize] = value;
        let sign = u32::from(value >> 63 != 0);
        let zero = u32::from(value == 0);
        cpu.flags = Flags::from_arm(sign << 31 | zero << 30 | 1 << 29);
    }

    fn access(
        &mut self,
        _: u16,
        vcpu: &mut Vcpu,
        word: u32,
        host: &mut dyn Host,
    ) -> Result<(), (u64, bool)> {
        let mut value = [0; 2];
        let va = vcpu.cpu.x[(word >> 5 & 31) as usize];
        host.read(vcpu, va, &mut value).map_err(|va| (va, false))?;
        vcpu.cpu.x[(word & 31) as usize] = u16::from_le_bytes(value).into();
        Ok(())
    }

    fn reach(&mut self, vcpu: &Vcpu, word: u32) -> Option<Reach> {
        let load = word >> 22 == LDR_WORD;
        let n = (word >> 5 & 31) as usize;
        (load || word >> 22 == STR_WORD).then(|| Reach {
            va: vcpu.cpu.x.get(n).copied().unwrap_or(vcpu.cpu.sp),
            bytes: 8,
            write: !load,
        })
    }
}
