//! Links the monitor into one flat file, where it is built for the bare machine.
use std::env::{VarError, var};

fn main() -> Result<(), VarError> {
    println!("cargo::rerun-if-changed=link.ld");
    if var("CARGO_CFG_TARGET_OS")? == "none" && var("CARGO_CFG_TARGET_ARCH")? == "aarch64" {
        let dir = var("CARGO_MANIFEST_DIR")?;
        println!("cargo::rustc-link-arg-bins=-T{dir}/link.ld");
        // It is linked where it runs, whatever its code would allow.
        for arg in ["--oformat=binary", "-no-pie"] {
            println!("cargo::rustc-link-arg-bins={arg}");
        }
    }
    Ok(())
}
