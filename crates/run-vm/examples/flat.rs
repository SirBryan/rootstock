//! Makes the file that a VMM loads from the monitor as the linker leaves it: `flat ELF FILE`.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [elf, file] = &args[..] else {
        return Err("usage: flat ELF FILE".into());
    };
    Ok(std::fs::write(file, run_vm::flat(&std::fs::read(elf)?)?)?)
}
