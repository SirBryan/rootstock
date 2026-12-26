//! Writes the device tree of a machine for a kernel to standard output, to look at with `dtc` or to
//! start the same kernel elsewhere: `device-tree CPUS RAM_MIB COMMAND_LINE`.
use std::io::Write;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [cpus, ram, command_line] = &args[..] else {
        return Err("usage: device-tree CPUS RAM_MIB COMMAND_LINE".into());
    };
    let ram = abi::Span {
        at: 1 << 30,
        len: ram.parse::<u64>()? << 20,
    };
    let tree = run_vm::device_tree(cpus.parse()?, ram, command_line);
    std::io::stdout().write_all(&tree)?;
    Ok(())
}
