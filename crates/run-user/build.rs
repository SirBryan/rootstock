//! On an arm64 host guest programs lie where their files say, and most say the linker's usual address.
//! So this program goes elsewhere: to `FIXED_END` in `src/arm64/program.rs`. It has to stay below 4 GiB,
//! as the C library's start names addresses near 0.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let is = |name: &str, value: &str| std::env::var(name).is_ok_and(|found| found == value);
    if is("CARGO_CFG_TARGET_ARCH", "aarch64") && is("CARGO_CFG_TARGET_ENV", "musl") {
        println!("cargo::rustc-link-arg=--image-base=0xc0000000");
    }
}
