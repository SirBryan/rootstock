//! Programs made word by word, and `run-user` on them, as a user would start it.
#![expect(dead_code, reason = "each file of tests uses a part of it")]

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

#[path = "../../src/words.rs"]
pub(crate) mod words;

/// `movz xD, #value, lsl #(16 * half)`
pub(crate) const fn movz(d: u32, value: u32, half: u32) -> u32 {
    0xd280_0000 | half << 21 | value << 5 | d
}
pub(crate) const SVC: u32 = 0xd400_0001;

/// In each segment, as in the file: the headers, then code, then data.
pub(crate) const CODE: u32 = 0x200;
pub(crate) const DATA: u32 = 0x800;
/// The guest's page, and so the size of a segment.
pub(crate) const PAGE: u32 = 0x4000;

pub(crate) const READ: u32 = 4;
pub(crate) const WRITE: u32 = 2;
pub(crate) const EXECUTE: u32 = 1;

/// A segment of one page.
pub(crate) struct Segment {
    pub(crate) rights: u32,
    pub(crate) code: Vec<u32>,
    pub(crate) data: Vec<u8>,
}

pub(crate) fn call(number: u32) -> [u32; 2] {
    [movz(8, number, 0), SVC]
}

/// An ELF file with these segments, one after the other from `base` on, entered at the first's code.
pub(crate) fn elf(kind: u16, base: u64, segments: &[Segment]) -> Vec<u8> {
    let mut file = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec();
    file.extend([kind, 183].map(u16::to_le_bytes).concat());
    file.extend(1u32.to_le_bytes());
    file.extend(
        [base + u64::from(CODE), 64, 0]
            .map(u64::to_le_bytes)
            .concat(),
    );
    file.extend(0u32.to_le_bytes());
    let count = segments.len() as u16;
    file.extend([64, 56, count, 64, 0, 0].map(u16::to_le_bytes).concat());
    let page = u64::from(PAGE);
    for (segment, offset) in segments.iter().zip((0..).step_by(PAGE as usize)) {
        file.extend([1, segment.rights].map(u32::to_le_bytes).concat());
        let at = base + offset;
        file.extend(
            [offset, at, at, page, page, page]
                .map(u64::to_le_bytes)
                .concat(),
        );
    }
    for (segment, start) in segments.iter().zip((0..).step_by(PAGE as usize)) {
        file.resize(start + CODE as usize, 0);
        file.extend(segment.code.iter().flat_map(|word| word.to_le_bytes()));
        assert!(file.len() <= start + DATA as usize);
        file.resize(start + DATA as usize, 0);
        file.extend(&segment.data);
        file.resize(start + PAGE as usize, 0);
    }
    file
}

/// Runs a file with these bytes. `name` is the test's.
#[expect(clippy::unwrap_used, reason = "a helper of the tests here")]
pub(crate) fn start(name: &str, file: &[u8], arguments: &[&str]) -> Output {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, file).unwrap();
    Command::new(env!("CARGO_BIN_EXE_run-user"))
        .arg(&path)
        .args(arguments)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[track_caller]
pub(crate) fn ended(output: &Output, status: i32, says: &str) {
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(status), "{errors}");
    assert!(errors.contains(says), "{errors}");
    assert_eq!(errors.is_empty(), says.is_empty(), "{errors}");
}
