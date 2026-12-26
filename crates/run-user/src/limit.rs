//! An end for code that has none.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use crate::{Error, Interrupter};

/// Interrupts a run that takes longer than some time, and at most twice that.
///
/// A thread looks at the number of the current run now and then, so that a run costs no system call.
pub(crate) struct Limit {
    runs: Arc<Runs>,
    /// The thread ends when this goes.
    _end: Sender<()>,
}

#[derive(Default)]
struct Runs {
    /// The number of the run; odd while it runs.
    current: AtomicU64,
    /// The one that took too long.
    late: AtomicU64,
}

impl Limit {
    pub(crate) fn new(time: Duration, interrupter: Interrupter) -> Result<Limit, Error> {
        let runs = Arc::new(Runs::default());
        let (end, ended) = mpsc::channel();
        let seen = Arc::clone(&runs);
        let watch = move || {
            let mut last = 0;
            while ended.recv_timeout(time) == Err(RecvTimeoutError::Timeout) {
                let current = seen.current.load(Ordering::SeqCst);
                if current == last && current % 2 == 1 {
                    seen.late.store(current, Ordering::SeqCst);
                    interrupter.interrupt();
                }
                last = current;
            }
        };
        thread::Builder::new()
            .spawn(watch)
            .map_err(|error| Error::System {
                attempt: "starting the thread that watches the time",
                bytes: 0,
                error,
            })?;
        Ok(Limit { runs, _end: end })
    }

    /// Before a run, and after it.
    pub(crate) fn turn(&self) {
        self.runs.current.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether there is a run, and it is the one that took too long. An interruption may arrive after its
    /// run.
    pub(crate) fn is_over(&self) -> bool {
        let current = self.runs.current.load(Ordering::SeqCst);
        current % 2 == 1 && self.runs.late.load(Ordering::SeqCst) == current
    }
}
