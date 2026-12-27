//! x86 code that runs in ring 0 of a machine of its own, without the monitor, and how long it takes there.
use std::mem::offset_of;
use std::time::Instant;

use run_vm::{End, Machine};

const CYCLES: u64 = 0x76;

/// For each time that something was done.
pub(crate) struct Cost {
    pub(crate) ns: f64,
    /// Of the CPU in the machine, where KVM gives that counters.
    pub(crate) cycles: Option<f64>,
}

/// Runs each part once, which does something so many times. A part has the serial port's address in `rdi` and 4 KiB of stack, and changes neither.
pub(crate) fn measure(
    parts: &[Vec<u8>],
    times: u32,
) -> Result<Vec<Cost>, Box<dyn std::error::Error>> {
    let mut lines = Vec::new();
    let mut machine = Machine::new(image(parts)).listen(|_, control| {
        lines.push((Instant::now(), control.counts()));
    });
    machine.count = vec![CYCLES];
    let outcome = machine.run()?;
    if outcome.end != End::Off {
        return Err(format!("ended by {:?}\n{}", outcome.end, outcome.cpus).into());
    }
    let times = f64::from(times);
    let measured = lines.windows(2).filter_map(|at| {
        let [(since, before), (until, now)] = at else {
            return None;
        };
        let ns = (*until - *since).as_secs_f64() * 1e9 / times;
        let cycles = match (before.as_deref(), now.as_deref()) {
            (Some([before]), Some([now])) => Some((now - before) as f64 / times),
            _ => None,
        };
        Some(Cost { ns, cycles })
    });
    Ok(measured.collect())
}

/// A line on the serial port before each part and at the end.
fn image(parts: &[Vec<u8>]) -> Vec<u8> {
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
    for part in parts {
        code.extend(line);
        code.extend(part);
    }
    code.extend(line);
    code.extend([0x66, 0xba]);
    code.extend(abi::PORT.to_le_bytes()); // mov dx, PORT
    code.push(0xb8);
    code.extend((abi::Call::Off as u32).to_le_bytes()); // mov eax, Off
    code.extend([0xef, 0xf4, 0xeb, 0xfd]); // out dx, eax, and hlt for ever
    code
}
