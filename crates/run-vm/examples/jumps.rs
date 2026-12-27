//! What a call through a register costs in ring 0 of a machine here, against one in a process: `cargo run --release -p run-vm
//! --example jumps`.
//!
//! With Automatic IBRS, which Linux turns on where a CPU has it, AMD's CPUs guess where such a jump goes and don't act on it,
//! outside of ring 3. That holds in a guest too, whatever the guest asks for. EL1's code runs in ring 0.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod on_kvm {
    use std::mem::offset_of;
    use std::time::Instant;

    use run_vm::{End, Machine};

    type Error = Box<dyn std::error::Error>;

    const ROUNDS: u32 = 20_000_000;
    const PARTS: [(&str, bool); 2] = [("through a register", true), ("direct", false)];
    const CYCLES: u64 = 0x76;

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

    /// A line on the serial port before each part and at the end.
    fn image() -> Vec<u8> {
        /// The entry for the second 256 GiB of the tables that the machine starts on, and a page of 1 GiB for it.
        const ENTRY: u64 = 0x2000 + 256 * 8;
        const PAGE: u64 = 1 << 38 | 0x83;
        /// The code and its stack.
        const MEMORY: u64 = 0x2000;
        let mut code = vec![0xeb, 30, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc]; // jmp behind the header
        code.extend(abi::MAGIC.to_le_bytes());
        code.extend(u64::from(abi::VERSION).to_le_bytes());
        code.extend(MEMORY.to_le_bytes());
        code.extend([0x48, 0xb8]);
        code.extend(PAGE.to_le_bytes()); // mov rax, PAGE
        code.extend([0x48, 0xa3]);
        code.extend(ENTRY.to_le_bytes()); // mov [ENTRY], rax
        code.extend([0x48, 0x8b, 0xbf]);
        code.extend((offset_of!(abi::Boot, low_base) as u32).to_le_bytes()); // mov rdi, [rdi + low_base]
        code.extend([0x48, 0x81, 0xc7]);
        code.extend(0x0900_0000_u32.to_le_bytes()); // add rdi, the serial port
        code.extend([0x48, 0x8d, 0x25, 0, 0x10, 0, 0]); // lea rsp, [4096 bytes on]
        let line = [0xc7, 0x07, b'\n', 0, 0, 0]; // mov dword ptr [rdi], '\n'
        for (_, through_register) in PARTS {
            code.extend(line);
            code.extend(calls(through_register));
        }
        code.extend(line);
        code.extend([0x66, 0xba]);
        code.extend(abi::PORT.to_le_bytes()); // mov dx, PORT
        code.push(0xb8);
        code.extend((abi::Call::Off as u32).to_le_bytes()); // mov eax, Off
        code.extend([0xef, 0xf4, 0xeb, 0xfd]); // out dx, eax, and hlt for ever
        code
    }

    pub(super) fn main() -> Result<(), Error> {
        let mut lines = Vec::new();
        let mut machine = Machine::new(image()).listen(|_, control| {
            lines.push((Instant::now(), control.counts()));
        });
        machine.count = vec![CYCLES];
        let outcome = machine.run()?;
        if outcome.end != End::Off {
            return Err(format!("ended by {:?}\n{}", outcome.end, outcome.cpus).into());
        }
        println!("a call                    process     ring 0 of a machine");
        for ((name, through_register), at) in PARTS.into_iter().zip(lines.windows(2)) {
            let process = in_process(&calls(through_register))?;
            let [(since, before), (until, now)] = at else {
                continue;
            };
            let rounds = f64::from(ROUNDS);
            let machine = (*until - *since).as_secs_f64() * 1e9 / rounds;
            print!("{name:20} {process:9.2} ns {machine:9.2} ns");
            if let (Some([before]), Some([now])) = (before.as_deref(), now.as_deref()) {
                print!(", {:.1} cycles", (now - before) as f64 / rounds);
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
