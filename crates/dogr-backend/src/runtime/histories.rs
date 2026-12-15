//! The stored history of each terminal, as the core runs it: where it lives, when it opens and who feeds it.
//! The storage itself is in `history/`; the design is in `docs/dogr-backend/storage.md`.

use super::{Core, State};
use crate::history::limits::{self, Owner};
use crate::history::{History, Options, Start, Tap};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The longest a restart or stop waits for histories to reach the disk.
const SETTLE: Duration = Duration::from_secs(5);

/// How often the disk limit over all terminals' histories is checked. Each terminal's own limit is kept by its
/// writer as it writes; this one only has to stop the sum from growing for long.
const TRIM: Duration = Duration::from_secs(15);

/// How long a terminal's output must pause before its buffered lines are written and fsynced, and before a
/// checkpoint of its screen is taken. A core that dies loses at most the lines of the last `QUIET` of a busy terminal.
const QUIET: Duration = Duration::from_secs(2);

/// How often that is looked at: a pause is noticed within this long after `QUIET`.
const QUIET_CHECK: Duration = Duration::from_millis(500);

/// How often the stored lines of every open history are looked at for `history` events: a subscriber hears at most
/// four a second about a terminal, however fast it prints.
const HISTORY_NEWS: Duration = Duration::from_millis(250);

/// Let go of the history of every finished terminal that nobody is using the counts of. A metrics call leaves a
/// finished terminal's history open (`api/history.rs`), because the counts and a pass that is still building live in
/// it; this closes it once the viewer has not asked for a while. A live terminal's history is never closed here.
///
/// * `st` - the core state, which keeps the open histories.
// TEST: runtime/tests.rs[a_finished_terminals_history_stays_open_only_while_its_counts_are_asked]
pub(super) fn close_unused(st: &mut State) {
    let State { histories, reg, .. } = st;
    histories.retain(|id, h| reg.terminals.get(id).is_none_or(|t| t.is_live()) || h.metrics().in_use());
}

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
    /// Returns `None` when there is no history, it cannot be opened (reported on stderr), or `history_disk_mb = 0`
    /// has history off (a history that is already open stays open until its terminal ends).
    // TEST: tests/history.rs[a_zero_disk_limit_stores_no_history]
    pub(crate) fn history(&self, st: &mut State, id: u32, create: bool) -> Option<Arc<History>> {
        if let Some(open) = st.histories.get(&id) {
            return Some(open.clone());
        }
        let dir = self.history_dir(id);
        if !create && !dir.is_dir() {
            return None;
        }
        // Off: nothing is recorded and nothing read. What an earlier run stored stays on disk until the terminal
        // is removed.
        let disk = self.settings().history_disk_bytes();
        if disk == 0 {
            return None;
        }
        match History::open(&dir, Options::limited(disk)) {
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
            Ok(mut tap) => {
                // A new program's history starts here: its first checkpoint is on disk before its first line.
                tap.epoch(screen);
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

    /// One pass of the disk limit over all terminals' histories (`history_disk_total_mb`): see `history::limits`.
    /// Waits for the disk, so call it off the async threads.
    // TEST: history/limits.rs[tests::a_pass_trims_open_and_closed_histories]
    pub(crate) fn trim_histories(&self) {
        let limit = self.settings().history_disk_total_bytes();
        // Only the list is made under the lock; the disk work is not.
        let owners: Vec<Owner> = {
            let st = self.lock();
            let owner = |(&id, t): (&u32, &crate::terminals::Terminal)| Owner {
                dir: self.history_dir(id),
                live: t.is_live(),
                history: st.histories.get(&id).cloned(),
            };
            st.reg.terminals.iter().map(owner).collect()
        };
        limits::trim(&owners, limit);
    }

    /// Run for the life of the core: keep all histories together under `history_disk_total_mb`.
    pub(crate) async fn trim_histories_often(self: Arc<Self>) {
        let mut tick = tokio::time::interval(TRIM);
        loop {
            tick.tick().await;
            let core = self.clone();
            let _ = tokio::task::spawn_blocking(move || core.trim_histories()).await;
        }
    }

    /// Run for the life of the core: tell the subscribers that asked for them when the stored lines of a terminal moved
    /// (`Core::announce_histories`). A tick that came late is not made up for, or two events would follow each other
    /// closer than the beat.
    // TEST: tests/history_events.rs[a_history_subscriber_hears_the_lines_move_a_few_times_a_second_and_nobody_else_does]
    pub(crate) async fn announce_histories_often(self: Arc<Self>) {
        let mut tick = tokio::time::interval(HISTORY_NEWS);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            self.announce_histories(&mut self.lock());
        }
    }

    /// Run for the life of the core: write the lines of every terminal whose output paused, so a quiet terminal's
    /// last lines are on disk, and take the checkpoint such a pause owes. Only hands them to the writer threads; it
    /// never waits for the disk.
    // TEST: history/tests.rs[idle_lines_are_flushed_by_the_quiet_check_only]
    // TEST: tests/history.rs[a_paused_terminal_gets_a_checkpoint]
    pub(crate) async fn flush_quiet_histories(self: Arc<Self>) {
        let mut tick = tokio::time::interval(QUIET_CHECK);
        loop {
            tick.tick().await;
            let histories: Vec<Arc<History>> = {
                let mut guard = self.lock();
                close_unused(&mut guard);
                let State { taps, screens, relays, last_output, histories, .. } = &mut *guard;
                for (id, tap) in taps.iter_mut() {
                    // A terminal that never printed counts as paused: its epoch checkpoint is already taken.
                    let paused = last_output.get(id).is_none_or(|t| t.elapsed() >= QUIET);
                    if let (true, Some(screen)) = (paused, screens.get(id)) {
                        tap.quiet(relays.get(id).map_or(0, crate::relay::Relay::held_len), screen);
                    }
                }
                histories.values().cloned().collect()
            };
            for history in histories {
                history.flush_if_quiet(QUIET);
            }
        }
    }
}
