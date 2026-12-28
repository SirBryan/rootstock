//! Whether each of a vCPU's frames is where it can be found again, for tests: at any moment between two calls of its [`Shadow`].
//!
//! A frame that is on no list is lost until the machine ends. Nothing goes wrong by that at once: there is less and less room, and after days
//! the vCPU does nothing but make some.
use super::{Box, GROUPS, LINK, NONE, Shadow};
use alloc::format;
use alloc::string::String;
use alloc::vec;

/// Whose a frame is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Whose {
    Nobodys,
    /// Of the high half that all sets share, or of the set of that number.
    Root(Option<usize>),
    Table(Option<usize>),
}

/// The owner of each frame.
struct Owners(Box<[Option<Whose>]>);

impl Owners {
    fn add(&mut self, frame: u64, whose: Whose) -> Result<usize, String> {
        let place = usize::try_from(frame).ok();
        let Some((frame, its)) = place.and_then(|n| Some((n, self.0.get_mut(n)?))) else {
            return Err(format!("{whose:?}: {frame:#x} is no frame"));
        };
        match its.replace(whose) {
            None => Ok(frame),
            Some(before) => Err(format!("frame {frame} is {before:?} and {whose:?}")),
        }
    }
}

impl Shadow {
    /// Whether each frame is free, a root, or on the list of one half, and once, and the sets are found by their ASIDs. `load` reads as
    /// [`Hardware::load`](super::Hardware::load) does on this vCPU.
    ///
    /// # Errors
    /// What is wrong.
    pub fn check_frames(&self, load: impl Fn(usize) -> u64) -> Result<(), String> {
        let mut owners = Owners(vec![None; self.shape.frames].into());
        let mut all = |mut list: u64, whose: Whose| {
            // A list that comes to one of its own again ends here too.
            while list != NONE {
                let frame = owners.add(list, whose)?;
                list = load(self.about(frame, LINK));
            }
            Ok::<_, String>(())
        };
        all(self.free, Whose::Nobodys)?;
        all(self.high_frames, Whose::Table(None))?;
        for (n, set) in self.sets.iter().enumerate() {
            all(set.frames, Whose::Table(Some(n)))?;
        }
        owners.add(self.high_root as u64, Whose::Root(None))?;
        let mut holders = [0; GROUPS];
        for (n, set) in self.sets.iter().enumerate() {
            if let Some(key) = set.key {
                owners.add(set.root as u64, Whose::Root(Some(n)))?;
                holders[usize::from(key.asid) % GROUPS] |= 1 << n;
            } else if set.frames != NONE {
                return Err(format!("set {n} is nobody's and has frames"));
            }
        }
        if holders != *self.holders {
            return Err(format!(
                "the sets by ASID are {holders:x?}, and are said to be {:x?}",
                self.holders
            ));
        }
        match owners.0.iter().position(Option::is_none) {
            None => Ok(()),
            Some(frame) => Err(format!("frame {frame} is on no list")),
        }
    }
}
