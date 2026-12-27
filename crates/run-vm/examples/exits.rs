//! What an access to a device costs that only the VMM can answer, in ring 0 of a machine without the monitor: `cargo run --release
//! -p run-vm --example exits`. The case `device` of `cargo xtask case` does the same in an ARM program, so what it takes longer is ours.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod ring_0;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    const TIMES: u32 = 50_000;
    /// The serial port's flags and its mask, at `rdi`: `mov eax, [rdi + 0x18]` and `mov dword ptr [rdi + 0x38], 0`.
    const PARTS: [(&str, &[u8]); 2] = [
        ("a read of a device", &[0x8b, 0x47, 0x18]),
        ("a write to a device", &[0xc7, 0x47, 0x38, 0, 0, 0, 0]),
    ];
    let parts = PARTS.map(|(_, access)| {
        let mut code = vec![0xb9];
        code.extend(TIMES.to_le_bytes()); // mov ecx, TIMES
        code.extend(access);
        code.extend([0xff, 0xc9, 0x75, (access.len() as u8 + 4).wrapping_neg()]); // dec ecx, jnz to the access
        code
    });
    for turn in 1..=5 {
        for ((name, _), cost) in PARTS.iter().zip(ring_0::measure(&parts, TIMES)?) {
            print!("{turn}: {name:20} {:9.1} ns", cost.ns);
            if let Some(cycles) = cost.cycles {
                print!(", {cycles:.0} cycles");
            }
            println!();
        }
    }
    Ok(())
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() {
    eprintln!("this needs Linux on x86-64");
}
