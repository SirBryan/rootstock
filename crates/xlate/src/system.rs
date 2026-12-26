//! System registers and operations that a unit reads and does itself.

use a64::{Inst, SysOp, SysReg};

use crate::asm::{Alu, Mem, RAX, Width};
use crate::emit::{Done, Emitter, Uncovered};
use crate::memory::above;
use crate::vop::VPXOR;

/// The operation that zeroes a block, of 64 bytes here.
pub(crate) const DC_ZVA: SysOp = SysOp::new(3, 7, 4, 1);

impl Emitter<'_> {
    /// The instructions of this module.
    pub(crate) fn system(&mut self, inst: &Inst) -> Done {
        match *inst {
            // The block is 2^4 words, and EL0 may clear one.
            Inst::Mrs {
                rt,
                reg: SysReg::DCZID_EL0,
            } => {
                self.asm.mov_imm(RAX, 4);
                self.write(rt, RAX);
            }
            Inst::Sys { op: DC_ZVA, rt } => {
                let [zero, ..] = self.vector_scratch();
                self.copy(Width::B64, RAX, rt);
                self.asm.alu_imm(Width::B64, Alu::And, RAX, -64);
                self.asm.vector(VPXOR, zero, zero, zero);
                for part in 0..4 {
                    let at = above(Mem::at(RAX, 0), 16 * part);
                    self.asm.vector_store_all(at, zero);
                }
            }
            _ => return Err(Uncovered),
        }
        Ok(())
    }
}
