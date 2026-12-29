//! The sizes that small blocks of memory come in: eight between one power of two and the next, so that little of a
//! block is left over: some 6 %. Most of what is allocated for long, what the code cache keeps about units, is of any size
//! up to some ten thousand bytes.

/// The largest. Anything above it is whole frames.
pub(crate) const MOST: usize = 32 << 10;
const LEAST: usize = 16;
pub(crate) const CLASSES: usize = 72;

/// Which size serves so many bytes, aligned so; `None`: none.
pub(crate) const fn class(size: usize, align: usize) -> Option<usize> {
    let size = if align > LEAST {
        // Only a power of two is a multiple of every smaller one.
        let most = if size > align { size } else { align };
        most.next_power_of_two()
    } else {
        size
    };
    // The frames that blocks are cut from are aligned to one frame.
    if size > MOST || align > 4096 {
        return None;
    }
    if size <= 8 * LEAST {
        return Some(if size == 0 { 0 } else { (size - 1) / LEAST });
    }
    // The size is above 2^power, by up to eight steps of an eighth of that.
    let power = (size - 1).ilog2();
    let step = ((size - 1) >> (power - 3)) & 7;
    Some((power as usize - 6) * 8 + step)
}

/// The bytes of a block of a class.
pub(crate) const fn size(class: usize) -> usize {
    if class < 8 {
        return (class + 1) * LEAST;
    }
    (class % 8 + 9) << (class / 8 + 3)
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
        for align in (0..13).map(|bits| 1 << bits) {
            for bytes in 0..=MOST {
                let size = class(bytes, align).map(size).unwrap();
                assert!(
                    size >= bytes && size.is_multiple_of(align.min(size)),
                    "{bytes}"
                );
                assert!(size >= align || align <= LEAST, "{bytes} at {align}");
            }
        }
        assert_eq!(class(16, 8192), None);
        assert_eq!(class(MOST, 8192), None);
    }
}
