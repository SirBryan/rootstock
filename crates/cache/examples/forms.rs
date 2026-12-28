//! `cargo run --release -p cache --example forms FILE > crates/image/src/side/frequent.rs`: counts what the rows of a translation file say, and
//! prints the table of the most frequent forms anew.
//!
//! A form says how long the code of an instruction is, how many instructions it is for, and what follows from the row before. It has no constant
//! and no address of the program that the unit was made from.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io::{Read, Seek, SeekFrom};

use cache::store::{File, units};

/// So many have a number: the others stand for what isn't in the table.
const COUNT: usize = 254;

struct OnDisk(fs::File, usize);

impl File for OnDisk {
    fn size(&self) -> usize {
        self.1
    }

    fn read(&self, at: usize, to: &mut [u8]) -> bool {
        let mut file = &self.0;
        let found = file.seek(SeekFrom::Start(at as u64));
        found.and_then(|_| file.read_exact(to)).is_ok()
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args_os().nth(1);
    let path = path.ok_or("which translation file?")?;
    let file = fs::File::open(path)?;
    let size = usize::try_from(file.metadata()?.len())?;

    let mut forms: BTreeMap<[u8; 4], u64> = BTreeMap::new();
    let (mut rows, mut bytes, mut frequent) = (0, 0, 0);
    units(&OnDisk(file, size), |unit| {
        let side = unit.view().notes().side;
        rows += side.count() as u64;
        bytes += side.parts()[0] as u64;
        for (form, is_frequent) in side.forms() {
            frequent += u64::from(is_frequent);
            if let Some(form) = form {
                *forms.entry(form).or_default() += 1;
            }
        }
    });
    if forms.len() < COUNT {
        return Err(format!("{rows} rows are too few to tell what is frequent").into());
    }

    let mut all: Vec<_> = forms.into_iter().collect();
    all.sort_by_key(|&(form, times)| (Reverse(times), form));
    all.truncate(COUNT);
    let percent = |part: u64| part as f64 * 100.0 / rows as f64;
    let with = all.iter().map(|(_, times)| times).sum();
    eprintln!(
        "{rows} rows of {:.2} bytes: {:.1} % have a form of today's table, and {:.1} % one of the new table",
        bytes as f64 / rows as f64,
        percent(frequent),
        percent(with),
    );

    println!(
        "//! The most frequent things that rows say: made by `cargo run --release -p cache --example forms FILE`, which README.md is about."
    );
    println!("\n/// As `Form::of` reads them, the most frequent first.\n#[rustfmt::skip]");
    println!("pub(super) const FORMS: [[u8; 4]; {COUNT}] = [");
    for line in all.chunks(8) {
        let line: Vec<_> = line.iter().map(|(form, _)| format!("{form:?}")).collect();
        println!("    {},", line.join(", "));
    }
    println!("];");
    Ok(())
}
