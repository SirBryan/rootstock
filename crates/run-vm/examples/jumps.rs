//! What a call through a register costs in ring 0 of a machine here, against one in a process: `cargo run --release -p run-vm
//! --example jumps`.
//!
//! With Automatic IBRS, which Linux turns on where a CPU has it, AMD's CPUs guess where such a jump goes and don't act on it,
//! outside of ring 3. That holds in a guest too, whatever the guest asks for. EL1's code runs in ring 0.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod ring_0;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod on_kvm {
    use std::time::Instant;

    use crate::ring_0::{self, Cost};

    type Error = Box<dyn std::error::Error>;

    const ROUNDS: u32 = 20_000_000;
    const PARTS: [(&str, bool); 2] = [("through a register", true), ("direct", false)];

    /// `ecx` times a call of a function with a chain of 16 additions, and the function behind the loop.
    fn calls(through_register: bool) -> Vec<u8> {
        let mut code = vec![0xb9];
        code.extend(ROUNDS.to_le_bytes()); // mov ecx, ROUNDS
        code.extend([0x48, 0x8d, 0x15, 11, 0, 0, 0]); // lea rdx, [the function]
        code.extend(if through_register {
            [0xff, 0xd2, 0x0f, 0x1f, 0x00] // call rdx, and a nop
        } else {
            [0xe8, 6, 0, 0, 0] // call the function
        });
        code.extend([0xff, 0xc9, 0x75, 0xf7]); // dec ecx, jnz to the call
        code.extend([0xeb, 2 + 16 * 3 + 1]); // jmp behind the function
        code.extend([0x31, 0xc0]); // xor eax, eax: it waits for no other call's
        code.extend([0x48, 0x01, 0xd8].repeat(16)); // add rax, rbx
        code.push(0xc3); // ret
        code
    }

    /// Nanoseconds for each call in this process.
    fn in_process(code: &[u8]) -> Result<f64, Error> {
        let mut code = code.to_vec();
        code.push(0xc3); // ret
        let len = 4096;
        assert!(code.len() <= len);
        let (all, private) = (
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
        );
        // SAFETY: new memory, wherever the kernel likes.
        let at = unsafe { libc::mmap(std::ptr::null_mut(), len, all, private, -1, 0) };
        if at == libc::MAP_FAILED {
            return Err(format!("mmap: {}", std::io::Error::last_os_error()).into());
        }
        // SAFETY: as long as the mapping at most, which nothing else uses.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at.cast(), code.len()) };
        let since = Instant::now();
        // SAFETY: the code above, which returns, uses the stack for a call at a time and changes only these registers.
        unsafe {
            std::arch::asm!("call {}", in(reg) at, inout("rax") 0_u64 => _, out("rcx") _, out("rdx") _);
        }
        Ok(since.elapsed().as_secs_f64() * 1e9 / f64::from(ROUNDS))
    }

    pub(super) fn main() -> Result<(), Error> {
        let parts = PARTS.map(|(_, through_register)| calls(through_register));
        let measured = ring_0::measure(&parts, ROUNDS)?;
        println!("a call                    process     ring 0 of a machine");
        for ((name, _), (code, Cost { ns, cycles })) in PARTS.iter().zip(parts.iter().zip(measured))
        {
            let process = in_process(code)?;
            print!("{name:20} {process:9.2} ns {ns:9.2} ns");
            if let Some(cycles) = cycles {
                print!(", {cycles:.1} cycles");
            }
            println!();
        }
        Ok(())
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    on_kvm::main()
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    eprintln!("this needs Linux on x86-64");
}
