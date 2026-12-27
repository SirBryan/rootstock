//! Links the x86-64 program into the flat file that a PC begins with.
use std::env::{VarError, var};

fn main() -> Result<(), VarError> {
    println!("cargo::rerun-if-changed=link.ld");
    if var("CARGO_CFG_TARGET_OS")? == "none" && var("CARGO_CFG_TARGET_ARCH")? == "x86_64" {
        let dir = var("CARGO_MANIFEST_DIR")?;
        println!("cargo::rustc-link-arg-bins=-T{dir}/link.ld");
        for arg in ["--oformat=binary", "--no-pie"] {
            println!("cargo::rustc-link-arg-bins={arg}");
        }
    }
    Ok(())
}
