//! System registers and SYS operations by their fields and by name.

use core::fmt;

use crate::inst::{SysOp, SysReg};
use crate::names::{OPS, REGS};

impl SysReg {
    /// The register `S<op0>_<op1>_<crn>_<crm>_<op2>`; `op0` is 2 or 3.
    #[must_use]
    pub const fn new(op0: u16, op1: u16, crn: u16, crm: u16, op2: u16) -> SysReg {
        SysReg(op0 << 14 | op1 << 11 | crn << 7 | crm << 3 | op2)
    }

    /// The field op0.
    #[must_use]
    pub const fn op0(self) -> u16 {
        self.0 >> 14
    }

    /// The field op1.
    #[must_use]
    pub const fn op1(self) -> u16 {
        self.0 >> 11 & 7
    }

    /// The field CRn.
    #[must_use]
    pub const fn crn(self) -> u16 {
        self.0 >> 7 & 15
    }

    /// The field CRm.
    #[must_use]
    pub const fn crm(self) -> u16 {
        self.0 >> 3 & 15
    }

    /// The field op2.
    #[must_use]
    pub const fn op2(self) -> u16 {
        self.0 & 7
    }

    /// The name Arm gives it for MRS, or for MSR (`write`); few differ.
    #[must_use]
    pub fn name(self, write: bool) -> Option<&'static str> {
        let i = REGS.binary_search_by_key(&self.0, |r| r.0).ok()?;
        let name = if write { REGS[i].2 } else { REGS[i].1 };
        (!name.is_empty()).then_some(name)
    }
}

/// `TCR_EL1`, or `S3_0_c15_c2_0` where Arm has no name for it.
impl fmt::Display for SysReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name(false).or(self.name(true)) {
            Some(n) => f.write_str(n),
            None => Numbered(*self).fmt(f),
        }
    }
}

/// A system register by its numbers, `S3_0_c15_c2_0`, whether or not it has a name.
pub(crate) struct Numbered(pub(crate) SysReg);

impl fmt::Display for Numbered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = self.0;
        write!(
            f,
            "S{}_{}_c{}_c{}_{}",
            r.op0(),
            r.op1(),
            r.crn(),
            r.crm(),
            r.op2()
        )
    }
}

impl fmt::Debug for SysReg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl SysOp {
    /// The operation `SYS #<op1>, <crn>, <crm>, #<op2>`.
    #[must_use]
    pub const fn new(op1: u16, crn: u16, crm: u16, op2: u16) -> SysOp {
        SysOp(op1 << 11 | crn << 7 | crm << 3 | op2)
    }

    /// The field op1.
    #[must_use]
    pub const fn op1(self) -> u16 {
        self.0 >> 11
    }

    /// The field CRn.
    #[must_use]
    pub const fn crn(self) -> u16 {
        self.0 >> 7 & 15
    }

    /// The field CRm.
    #[must_use]
    pub const fn crm(self) -> u16 {
        self.0 >> 3 & 15
    }

    /// The field op2.
    #[must_use]
    pub const fn op2(self) -> u16 {
        self.0 & 7
    }

    /// Arm's name for it: `TLBI VAE1IS`, `DC ZVA`, `IC IVAU`, `AT S1E1R`.
    #[must_use]
    pub fn name(self) -> Option<&'static str> {
        OPS.binary_search_by_key(&self.0, |r| r.0)
            .ok()
            .map(|i| OPS[i].1)
    }
}

/// Its name, or `#3, c7, c4, #1`.
impl fmt::Display for SysOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => f.write_str(n),
            None => write!(
                f,
                "#{}, c{}, c{}, #{}",
                self.op1(),
                self.crn(),
                self.crm(),
                self.op2()
            ),
        }
    }
}

impl fmt::Debug for SysOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::string::ToString;

    use super::*;

    #[test]
    fn registers_have_the_names_and_numbers_of_the_manual() {
        assert_eq!(SysReg::TCR_EL1, SysReg::new(3, 0, 2, 0, 2));
        assert_eq!(SysReg::NZCV, SysReg::new(3, 3, 4, 2, 0));
        assert_eq!(SysReg::DBGBVR3_EL1, SysReg::new(2, 0, 0, 3, 4));
        assert_eq!(SysReg::ICC_IAR1_EL1.name(true), None);
        assert_eq!(SysReg::new(3, 0, 15, 2, 0).to_string(), "S3_0_c15_c2_0");
        assert!(REGS.is_sorted_by_key(|r| r.0) && OPS.is_sorted_by_key(|r| r.0));
    }

    #[test]
    fn sys_operations_have_the_names_of_the_manual() {
        assert_eq!(SysOp::new(0, 8, 3, 1).to_string(), "TLBI VAE1IS");
        assert_eq!(SysOp::new(3, 7, 4, 1).to_string(), "DC ZVA");
        assert_eq!(SysOp::new(3, 7, 5, 1).to_string(), "IC IVAU");
        assert_eq!(SysOp::new(0, 7, 1, 0).to_string(), "IC IALLUIS");
        assert_eq!(SysOp::new(3, 7, 9, 6).to_string(), "#3, c7, c9, #6");
    }
}
