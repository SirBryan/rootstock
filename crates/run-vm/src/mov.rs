//! The access to a device behind which a vCPU came out, read from the instruction's bytes, for a hypervisor that doesn't finish it by itself.
//! `abi` promises a plain `mov` of 1, 2, 4 or 8 bytes between a register and memory, so all else is an error that names it.

/// Between the register of that number, as x86-64 counts them, and the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Mov {
    pub(crate) write: bool,
    /// How much of the register: 1, 2, 4 or 8 bytes.
    pub(crate) bytes: u32,
    pub(crate) register: u32,
    /// The instruction's own length.
    pub(crate) len: u64,
}

impl Mov {
    pub(crate) fn of(code: &[u8]) -> Result<Mov, String> {
        let told = |what: &str| format!("{what}, in the instruction {code:02x?} at a device");
        let byte = |at: usize| {
            let byte = code.get(at).copied();
            byte.ok_or_else(|| told("not all of it is there"))
        };
        let mut at = 0;
        let is_short = byte(at)? == 0x66;
        at += usize::from(is_short);
        let rex = Some(byte(at)?).filter(|byte| byte & 0xf0 == 0x40);
        at += usize::from(rex.is_some());
        let has = |bit: u8| rex.is_some_and(|rex| rex & bit != 0);
        let opcode = byte(at)?;
        if !(0x88..=0x8b).contains(&opcode) {
            return Err(told("no plain mov of a register"));
        }
        let bytes = match opcode & 1 {
            0 => 1,
            _ if has(8) => 8,
            _ if is_short => 2,
            _ => 4,
        };
        let form = byte(at + 1)?;
        let (mode, low) = (form >> 6, form & 7);
        if mode == 3 {
            return Err(told("a mov that goes to no memory"));
        }
        let register = u32::from(form >> 3 & 7) | if has(4) { 8 } else { 0 };
        if bytes == 1 && rex.is_none() && register >= 4 {
            return Err(told("a mov of the second byte of a register"));
        }
        // One more byte for the sum of two registers, whose first may be a number in the instruction instead.
        let (sum, base) = if low == 4 {
            (1, byte(at + 2)? & 7)
        } else {
            (0, low)
        };
        let number = match mode {
            0 if base == 5 => 4,
            0 => 0,
            1 => 1,
            _ => 4,
        };
        let len = at + 2 + sum + number;
        byte(len - 1)?;
        Ok(Mov {
            write: opcode & 2 == 0,
            bytes,
            register,
            len: len as u64,
        })
    }

    /// Of a register that holds `value`, what a write brings to the device.
    pub(crate) fn written(&self, value: u64) -> u64 {
        value & u64::MAX >> (64 - 8 * self.bytes)
    }

    /// What the register holds behind a read that brought `value`, if it held `before`: 4 bytes clear those above, fewer leave them.
    pub(crate) fn read(&self, before: u64, value: u64) -> u64 {
        let value = self.written(value);
        if self.bytes < 4 {
            before & !self.written(u64::MAX) | value
        } else {
            value
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(code: &[u8], write: bool, bytes: u32, register: u32) {
        let len = code.len() as u64;
        // What is behind it doesn't belong to it.
        let more = [code, &[0xc3, 0x90]].concat();
        let expected = Mov {
            write,
            bytes,
            register,
            len,
        };
        assert_eq!(Mov::of(&more), Ok(expected), "{code:02x?}");
        assert_eq!(Mov::of(code), Ok(expected), "{code:02x?}");
        for short in 0..code.len() {
            assert!(Mov::of(&code[..short]).is_err(), "{:02x?}", &code[..short]);
        }
    }

    #[test]
    fn a_plain_mov_says_its_register_size_direction_and_length() {
        is(&[0x8a, 0x06], false, 1, 0); // mov al, [rsi]
        is(&[0x40, 0x8a, 0x3e], false, 1, 7); // mov dil, [rsi]
        is(&[0x44, 0x88, 0x07], true, 1, 8); // mov [rdi], r8b
        is(&[0x66, 0x8b, 0x0e], false, 2, 1); // mov cx, [rsi]
        is(&[0x66, 0x44, 0x89, 0x3f], true, 2, 15); // mov [rdi], r15w
        is(&[0x8b, 0x06], false, 4, 0); // mov eax, [rsi]
        is(&[0x41, 0x89, 0x10], true, 4, 2); // mov [r8], edx
        is(&[0x48, 0x8b, 0x1e], false, 8, 3); // mov rbx, [rsi]
        is(&[0x4c, 0x89, 0x27], true, 8, 12); // mov [rdi], r12
    }

    #[test]
    fn every_way_to_say_an_address_has_its_length() {
        is(&[0x8b, 0x46, 0x10], false, 4, 0); // mov eax, [rsi + 0x10]
        is(&[0x8b, 0x86, 0, 1, 0, 0], false, 4, 0); // mov eax, [rsi + 0x100]
        is(&[0x8b, 0x05, 0, 1, 0, 0], false, 4, 0); // mov eax, [rip + 0x100]
        is(&[0x8b, 0x04, 0x24], false, 4, 0); // mov eax, [rsp]
        is(&[0x8b, 0x44, 0x24, 0x10], false, 4, 0); // mov eax, [rsp + 0x10]
        is(&[0x8b, 0x84, 0x8e, 0, 1, 0, 0], false, 4, 0); // mov eax, [rsi + 4 * rcx + 0x100]
        is(&[0x8b, 0x04, 0x25, 0, 1, 0, 0], false, 4, 0); // mov eax, [0x100]
        is(&[0x41, 0x8b, 0x45, 0], false, 4, 0); // mov eax, [r13]
        is(&[0x41, 0x8b, 0x04, 0x24], false, 4, 0); // mov eax, [r12]
    }

    #[test]
    fn what_abi_does_not_promise_is_named() {
        let told = |code: &[u8], what: &str| {
            let error = Mov::of(code).expect_err(what);
            assert!(error.starts_with(what), "{error}");
        };
        told(&[0x8b, 0xc6], "a mov that goes to no memory"); // mov eax, esi
        told(&[0x8a, 0x26], "a mov of the second byte"); // mov ah, [rsi]
        told(&[0xc7, 0x07, 1, 0, 0, 0], "no plain mov"); // mov dword [rdi], 1
        told(&[0x0f, 0xb6, 0x06], "no plain mov"); // movzx eax, byte [rsi]
        told(&[0x0f, 0x38, 0xf0, 0x06], "no plain mov"); // movbe eax, [rsi]
        told(&[0xf0, 0x87, 0x07], "no plain mov"); // lock xchg [rdi], eax
        told(&[0xf3, 0xa5], "no plain mov"); // rep movsd
        told(&[0xc5, 0xf9, 0x6f, 0x06], "no plain mov"); // vmovdqa xmm0, [rsi]
        told(&[], "not all of it");
    }

    #[test]
    fn a_register_keeps_above_one_or_two_bytes_what_it_held() {
        let of = |code: &[u8]| Mov::of(code).unwrap();
        let (before, value) = (0x1122_3344_5566_7788, 0xffff_eeee_dddd_ccbb);
        assert_eq!(of(&[0x8a, 0x06]).read(before, value), 0x1122_3344_5566_77bb);
        assert_eq!(
            of(&[0x66, 0x8b, 0x06]).read(before, value),
            0x1122_3344_5566_ccbb
        );
        assert_eq!(of(&[0x8b, 0x06]).read(before, value), 0xdddd_ccbb);
        assert_eq!(of(&[0x48, 0x8b, 0x06]).read(before, value), value);
        assert_eq!(of(&[0x66, 0x89, 0x06]).written(before), 0x7788);
    }
}
