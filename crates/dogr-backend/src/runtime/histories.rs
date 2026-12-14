//! The stored history of each terminal, as the core runs it: where it lives, when it opens and who feeds it.
//! The storage itself is in `history/`; the design is in `docs/dogr-backend/storage.md`.

use super::{Core, State};
use crate::history::{History, Options, Start, Tap};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The longest a restart or stop waits for histories to reach the disk.
const SETTLE: Duration = Duration::from_secs(5);

/// How long a terminal's output must pause before its buffered lines are written and fsynced, and how often that is
/// looked at. A core that dies loses at most the lines of the last `QUIET` of a busy terminal.
const QUIET: Duration = Duration::from_secs(2);

impl Core {
    /// `<state>/history/<address>`: the folder of terminal `id`'s history, which is gone with the terminal.
    pub(crate) fn history_dir(&self, id: u32) -> PathBuf {
        self.paths.state.join("history").join(crate::terminals::address(id))
    }

    /// The open history of terminal `id`, opening it first when it is not open yet.
    ///
    /// * `st` - the core state, which keeps the open histories.
    /// * `id` - the terminal.
    /// * `create` - open an empty history for a terminal that has none; false opens only what is on disk (a
    ///   finished terminal read after a restart must not leave a folder behind).
    ///
    /// Returns `None` when there is no history, or it cannot be opened (reported on stderr).
    pub(crate) fn history(&self, st: &mut State, id: u32, create: bool) -> Option<Arc<History>> {
        if let Some(open) = st.histories.get(&id) {
            return Some(open.clone());
        }
        let dir = self.history_dir(id);
        if !create && !dir.is_dir() {
            return None;
        }
        match History::open(&dir, Options::default()) {
            Ok(history) => {
                let history = Arc::new(history);
                st.histories.insert(id, history.clone());
                Some(history)
            }
            Err(e) => {
                let _ = writeln!(io::stderr(), "core: no history for {}: {e}", crate::terminals::address(id));
                None
            }
        }
    }

    /// Start recording terminal `id`'s screen, replacing whatever recorded it before.
    ///
    /// * `st` - the core state; the terminal's screen must be in it.
    /// * `id` - the terminal.
    /// * `start` - where on the screen recording begins.
    /// * `gap` - lines may be missing right before the next one (a screen rebuilt by replay, or a new process).
    pub(crate) fn start_history(&self, st: &mut State, id: u32, start: Start, gap: bool) {
        st.taps.remove(&id);
        let Some(history) = self.history(st, id, true) else { return };
        let Some(screen) = st.screens.get_mut(&id) else { return };
        match Tap::new(history, screen, start, gap) {
            Ok(tap) => {
                st.taps.insert(id, tap);
            }
            Err(e) => {
                let _ = writeln!(io::stderr(), "core: no history for {}: {e}", crate::terminals::address(id));
            }
        }
    }

    /// A new terminal's history starts empty: a folder left by an older registry that reused the id is deleted.
    ///
    /// * `st` - the core state; the terminal's screen must be in it.
    /// * `id` - the terminal.
    pub(crate) fn begin_history(&self, st: &mut State, id: u32) {
        st.taps.remove(&id);
        st.histories.remove(&id);
        let _ = std::fs::remove_dir_all(self.history_dir(id));
        self.start_history(st, id, Start::Origin, false);
    }

    /// The terminal is gone: delete its history without waiting for the disk (the writer thread does the work).
    ///
    /// * `st` - the core state.
    /// * `id` - the terminal.
    pub(crate) fn forget_history(&self, st: &mut State, id: u32) {
        st.taps.remove(&id);
        match st.histories.remove(&id) {
            Some(history) => history.discard(),
            None => {
                let dir = self.history_dir(id);
                std::thread::spawn(move || {
                    let _ = std::fs::remove_dir_all(dir);
                });
            }
        }
    }

    /// Wait until every line of every open history is on disk and fsynced, before a planned restart or a stop. A
    /// failing disk cannot hold it for long: it gives up after a few seconds.
    pub(crate) async fn settle_histories(&self) {
        let histories: Vec<Arc<History>> = self.lock().histories.values().cloned().collect();
        if histories.is_empty() {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            let end = Instant::now() + SETTLE;
            for history in histories {
                history.wait(end.saturating_duration_since(Instant::now()));
            }
        })
        .await;
    }

    /// Run for the life of the core: write the lines of every terminal whose output paused, so a quiet terminal's
    /// last lines are on disk. Only hands the lines to the writer threads; it never waits for the disk.
    // TEST: history/tests.rs[idle_lines_are_flushed_by_the_quiet_check_only]
    pub(crate) async fn flush_quiet_histories(self: Arc<Self>) {
        let mut tick = tokio::time::interval(QUIET);
        loop {
            tick.tick().await;
            let histories: Vec<Arc<History>> = self.lock().histories.values().cloned().collect();
            for history in histories {
                history.flush_if_quiet(QUIET);
            }
        }
    }
}
