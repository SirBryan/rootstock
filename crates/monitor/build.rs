//! Links the monitor by its own script, where it is built for the bare machine.
use std::env::{VarError, var};

fn main() -> Result<(), VarError> {
    println!("cargo::rerun-if-changed=link.ld");
    if var("CARGO_CFG_TARGET_OS")? == "none" {
        let dir = var("CARGO_MANIFEST_DIR")?;
        println!("cargo::rustc-link-arg-bins=-T{dir}/link.ld");
    }
    Ok(())
}
