//! The sizes that small blocks of memory come in: four between one power of two and the next, so that little of a
//! block is left over. Most of what is allocated for long, what the code cache keeps about units, is of any size
//! up to some hundred bytes.

/// The largest. Anything above it is whole frames.
pub(crate) const MOST: usize = 2048;
const LEAST: usize = 16;
pub(crate) const CLASSES: usize = 24;

/// Which size serves so many bytes, aligned so; `None`: none.
pub(crate) const fn class(size: usize, align: usize) -> Option<usize> {
    let size = if align > LEAST {
        // Only a power of two is a multiple of every smaller one.
        let most = if size > align { size } else { align };
        most.next_power_of_two()
    } else {
        size
    };
    if size > MOST {
        return None;
    }
    if size <= 4 * LEAST {
        return Some(if size == 0 { 0 } else { (size - 1) / LEAST });
    }
    // The size is above 2^power, by up to four steps of a quarter of that.
    let power = (size - 1).ilog2();
    let step = ((size - 1) >> (power - 2)) & 3;
    Some((power as usize - 5) * 4 + step)
}

/// The bytes of a block of a class.
pub(crate) const fn size(class: usize) -> usize {
    if class < 4 {
        return (class + 1) * LEAST;
    }
    (class % 4 + 5) << (class / 4 + 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_is_large_enough_and_no_other_would_be_smaller() {
        assert_eq!(size(CLASSES - 1), MOST);
        for bytes in 0..=MOST {
            let class = class(bytes, 1).unwrap();
            assert!(size(class) >= bytes, "{bytes}");
            assert!(class == 0 || size(class - 1) < bytes, "{bytes}");
        }
        assert_eq!(class(MOST + 1, 1), None);
    }

    #[test]
    fn a_block_is_aligned_as_was_asked() {
        for align in (0..12).map(|bits| 1 << bits) {
            for bytes in 0..=MOST {
                let size = class(bytes, align).map(size).unwrap();
                assert!(
                    size >= bytes && size.is_multiple_of(align.min(size)),
                    "{bytes}"
                );
                assert!(size >= align || align <= LEAST, "{bytes} at {align}");
            }
        }
        assert_eq!(class(16, 4096), None);
    }
}
