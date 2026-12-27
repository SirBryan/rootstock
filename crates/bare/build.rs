//! Links the ARM programs into one flat file, where they are built for the bare machine.
use std::env::{VarError, var};

fn main() -> Result<(), VarError> {
    println!("cargo::rerun-if-changed=link.ld");
    println!("cargo::rerun-if-env-changed=BARE_BOARD");
    if var("CARGO_CFG_TARGET_OS")? == "none" && var("CARGO_CFG_TARGET_ARCH")? == "aarch64" {
        let dir = var("CARGO_MANIFEST_DIR")?;
        println!("cargo::rustc-link-arg-bins=-T{dir}/link.ld");
        // As the library has it.
        let load = if var("BARE_BOARD").is_ok() {
            "0x100200000"
        } else {
            "0x40200000"
        };
        println!("cargo::rustc-link-arg-bins=--defsym=LOAD={load}");
        // Its relocations are applied at the load address already, and kept for the move, those in constants
        // too.
        for arg in [
            "--oformat=binary",
            "-pie",
            "--no-dynamic-linker",
            "--apply-dynamic-relocs",
            "-znotext",
        ] {
            println!("cargo::rustc-link-arg-bins={arg}");
        }
    }
    Ok(())
}
