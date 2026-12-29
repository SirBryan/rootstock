//! One look into a tree that a function answers with, or goes on without: the borrow checker takes what was looked in for borrowed in both
//! cases, so without this there would have to be a second look. A hot path.

/// What `find` finds in `there`, or `there` again.
pub(crate) fn look<'a, T, R>(
    there: &'a mut T,
    find: impl for<'b> FnOnce(&'b mut T) -> Option<&'b mut R>,
) -> Result<&'a mut R, &'a mut T> {
    let there = core::ptr::from_mut(there);
    // SAFETY: it is borrowed for all of 'a, and only through this until `find` is back.
    match find(unsafe { &mut *there }) {
        Some(found) => Ok(found),
        // SAFETY: nothing that `find` made of the first borrow is left: that could be nowhere but in its answer, as it takes one of any length.
        None => Err(unsafe { &mut *there }),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use alloc::collections::BTreeMap;

    use super::*;

    /// The list of a number, which is begun if there is none.
    fn list(of: &mut BTreeMap<u32, u32>, number: u32) -> &mut u32 {
        match look(of, |of| of.get_mut(&number)) {
            Ok(list) => list,
            Err(of) => of.entry(number).or_insert(7),
        }
    }

    #[test]
    fn what_was_looked_in_can_be_changed_where_nothing_was_found() {
        let mut of = BTreeMap::new();
        *list(&mut of, 1) += 1;
        *list(&mut of, 1) += 1;
        *list(&mut of, 2) += 1;
        assert_eq!(of, BTreeMap::from([(1, 9), (2, 8)]));
    }
}
