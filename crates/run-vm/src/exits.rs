//! What KVM itself counts of a vCPU: how often it left the virtual machine, and why, and how long it slept.
//!
//! KVM gives each vCPU a file for that, whose head says what it counts, by names ("KVM_GET_STATS_FD" in its
//! documentation). Reading it stops nobody.
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::FileExt;

/// `struct kvm_stats_header`, in 32-bit words: its first is of no use here.
const HEAD: usize = 6 * 4;
/// `struct kvm_stats_desc` without its name.
const DESCRIPTION: usize = 16;

/// One number of the file: its name, and where it is.
#[derive(Debug, PartialEq, Eq)]
struct Place {
    name: String,
    at: u64,
}

pub(crate) struct Counts {
    file: File,
    places: Vec<Place>,
}

impl Counts {
    /// `None` if this KVM's file is not of the known form.
    pub(crate) fn new(file: File) -> Option<Counts> {
        let mut head = [0; HEAD];
        file.read_exact_at(&mut head, 0).ok()?;
        let [_, name_len, count, _, descriptions, data] = words(&head)?;
        let mut all = vec![0; (DESCRIPTION + name_len as usize).checked_mul(count as usize)?];
        file.read_exact_at(&mut all, descriptions.into()).ok()?;
        let places = places(&all, name_len as usize, data)?;
        Some(Counts { file, places })
    }

    /// Adds what it says now to `sums`.
    pub(crate) fn add_to(&self, sums: &mut BTreeMap<String, u64>) {
        for Place { name, at } in &self.places {
            let mut value = [0; 8];
            if self.file.read_exact_at(&mut value, *at).is_ok() {
                *sums.entry(name.clone()).or_default() += u64::from_ne_bytes(value);
            }
        }
    }
}

fn words<const N: usize>(bytes: &[u8]) -> Option<[u32; N]> {
    let mut words = bytes
        .as_chunks()
        .0
        .iter()
        .map(|word| u32::from_ne_bytes(*word));
    let mut all = [0; N];
    for word in &mut all {
        *word = words.next()?;
    }
    Some(all)
}

/// The numbers that only grow, but for tables of them.
fn places(descriptions: &[u8], name_len: usize, data: u32) -> Option<Vec<Place>> {
    /// The low bits of the flags: what kind it is, 0 for a sum.
    const KIND: u32 = 15;
    let mut places = Vec::new();
    for one in descriptions.chunks_exact(DESCRIPTION + name_len) {
        let (fields, name) = one.split_at_checked(DESCRIPTION)?;
        let [flags, exponent_and_size, offset, _] = words(fields)?;
        let numbers = exponent_and_size >> 16;
        if flags & KIND == 0 && numbers == 1 {
            let name = name.split(|byte| *byte == 0).next()?;
            places.push(Place {
                name: String::from_utf8_lossy(name).into_owned(),
                at: u64::from(data) + u64::from(offset),
            });
        }
    }
    Some(places)
}

#[cfg(test)]
mod tests {
    use super::{Place, places};

    #[test]
    fn a_sum_is_found_by_its_name_and_a_table_is_not() {
        let one = |flags: u32, numbers: u32, offset: u32, name: &[u8; 8]| {
            let fields = [flags, numbers << 16, offset, 0].map(u32::to_ne_bytes);
            [fields.as_flattened(), name].concat()
        };
        let all = [
            one(0, 1, 8, b"exits\0\0\0"),
            one(3, 32, 16, b"times\0\0\0"),
            one(0, 1, 272, b"io_exits"),
        ];
        let place = |name: &str, at| Place {
            name: name.to_owned(),
            at,
        };
        assert_eq!(
            places(&all.concat(), 8, 4096),
            Some(vec![place("exits", 4104), place("io_exits", 4368)])
        );
        assert_eq!(places(&[0; 7], 8, 0), Some(Vec::new()));
    }
}
