//! The screen and the history recorder of a terminal found running when its holder is adopted.
//!
//! After a planned restart the saved screen is restored and its history continues exactly. After a crash there is no
//! saved screen: the core rebuilds one from the history folder's checkpoint when it can, and from the holder's tail
//! when it cannot (`docs/dogr-backend/storage.md` 3.5, item 3). The decision itself is `history::recover::plan`.

use super::{Core, State};
use crate::history::{Carried, Start, Tap, ckpt, recover, store};
use crate::holder_proto as proto;
use crate::relay::Relay;
use ghostty_vt::Terminal as Screen;
use std::io::{self, Write};

/// What adopting one terminal builds from the holder's tail.
pub(super) struct Rebuilt {
    /// The screen after the whole tail.
    pub screen: Screen,
    /// The relay the tail went through (it knows what the program turned on, such as win32 input).
    pub relay: Relay,
    /// The history recorder, `None` when history is off or could not be opened.
    pub tap: Option<Tap>,
}

impl Core {
    /// Build the screen and the history recorder of an adopted terminal.
    ///
    /// * `st` - the core state, which keeps the open histories.
    /// * `h` - the terminal as its holder reports it; `h.raw_offset` is where `tail` starts in the holder's output.
    /// * `tail` - the output the holder kept.
    /// * `saved` - the screen saved by a planned restart, which is exact; `None` after a crash or a reconnect.
    /// * `carried` - what the old tap kept next to `saved` (where its first unexported row was); `None` when the
    ///   old core did not keep it, and then the tap starts at the edge of scrollback.
    ///
    /// Returns the screen and recorder. Without `saved` the screen is only as good as the checkpoint or the tail
    /// allow, and the caller reports it `inexact`.
    // TEST: tests/m1.rs[core_crash_adopts_terminals_and_recovers_the_screen], tests/history.rs
    pub(super) fn rebuild(
        &self,
        st: &mut State,
        h: &proto::HeldTerminal,
        tail: &[u8],
        saved: Option<Screen>,
        carried: Option<Carried>,
    ) -> Rebuilt {
        let id = h.id;
        let exact = saved.is_some();
        if !exact && let Some(rebuilt) = self.restore_from_checkpoint(st, h, tail) {
            return rebuilt;
        }
        let mut screen = saved.unwrap_or_else(|| Screen::new(h.cols, h.rows, self.history_bytes()));
        screen.set_xtversion(&st.reg.terminals[&id].identity);
        let replay_from =
            if exact { h.saved_offset.saturating_sub(h.raw_offset).min(tail.len() as u64) as usize } else { 0 };
        // A restored screen continues its history where the last run stopped, so its tail is stored as it
        // replays. A rebuilt one replays into nothing: what it scrolls away may already be stored, so the
        // history starts under it and says that lines may be missing.
        let history = self.history(st, id, true);
        let stored = history.as_ref().map_or(0, |h| h.next_seq());
        let mut tap = history.clone().filter(|_| exact).and_then(|history| {
            let start = match carried {
                Some(carried) => Start::Carried(carried),
                None if stored == 0 => Start::Origin,
                None => Start::Resume,
            };
            let mut tap = Tap::new(history, &mut screen, start, false).ok()?;
            // The restored screen has been given the holder's output up to where the replay starts.
            tap.set_raw_offset(h.raw_offset + replay_from as u64);
            Some(tap)
        });
        // Through a relay, like live output, so requests the screen doesn't keep are seen.
        let mut relay = Relay::default();
        match tap.as_mut() {
            Some(tap) => drop(tap.feed(&mut relay, &mut screen, &tail[replay_from..])),
            None => drop(relay.feed(&mut screen, &tail[replay_from..])),
        }
        relay.flush(&mut screen);
        if let Some(tap) = tap.as_mut() {
            tap.run(&mut screen, b"");
        } else if let Some(history) = history {
            let start = if stored == 0 { Start::Origin } else { Start::Top };
            tap = Tap::new(history.clone(), &mut screen, start, stored > 0 || h.raw_offset > 0).ok();
            if let Some(tap) = tap.as_mut() {
                // The screen was rebuilt from the whole tail, so it has the holder's output up to its end.
                tap.set_raw_offset(h.raw_offset + tail.len() as u64);
                // Whatever checkpoint the folder holds is of another run of this history: a crash from here on must
                // not rebuild from it, and cut away the lines this run stores. This run's own comes first.
                history.reset_checkpoint();
                tap.epoch(&screen);
            }
        }
        Rebuilt { screen, relay, tap }
    }

    /// After a crash, rebuild the terminal from the checkpoint in its history folder, when there is a usable one.
    /// The folder is cut back to the checkpoint's seq, and the holder's output from the checkpoint on is replayed
    /// through a recorder that stores its lines again: history keeps every line once, and none is missing.
    ///
    /// * `st` - the core state; a terminal whose history is already open here is not touched (a reconnect: its
    ///   writer is running, and a cut under it would corrupt the folder).
    /// * `h`, `tail` - as for [`Core::rebuild`].
    ///
    /// Returns `None` when the terminal has no usable checkpoint, history is off, or anything failed (reported on
    /// stderr); the caller then rebuilds from the whole tail.
    // TEST: tests/m1.rs[a_crash_with_history_loses_and_repeats_no_line]
    fn restore_from_checkpoint(&self, st: &mut State, h: &proto::HeldTerminal, tail: &[u8]) -> Option<Rebuilt> {
        let id = h.id;
        let dir = self.history_dir(id);
        if st.histories.contains_key(&id) || self.settings().history_disk_bytes() == 0 || !dir.is_dir() {
            return None;
        }
        let report = |what: &str, e: io::Error| {
            let _ = writeln!(io::stderr(), "core: {what} for {}: {e}", crate::terminals::address(id));
        };
        let found = ckpt::read(&dir).unwrap_or_else(|e| {
            report("unreadable checkpoint", e);
            None
        });
        let plan = recover::plan(found.as_ref(), h.raw_offset, tail.len() as u64);
        if let Some(seq) = plan.cut_to
            && let Err(e) = store::cut_dir_to(&dir, seq)
        {
            report("history not cut back", e);
            return None;
        }
        let c = found.filter(|_| plan.replay)?;
        let history = self.history(st, id, true)?;
        // Older segments evicted past the checkpoint cannot be cut back to it: the lines would be stored twice.
        if history.next_seq() != c.committed_next_seq {
            return None;
        }
        let (mut screen, mut tap) = Tap::restore(history, &c, self.history_bytes(), h.cols, h.rows)
            .inspect_err(|e| report("no screen from the checkpoint", io::Error::new(e.kind(), e.to_string())))
            .ok()?;
        screen.set_xtversion(&st.reg.terminals[&id].identity);
        // `plan` kept the checkpoint inside the tail, so this is a valid index.
        let rest = tail.get((c.holder_raw_offset - h.raw_offset) as usize..)?;
        let mut relay = Relay::default();
        drop(tap.feed(&mut relay, &mut screen, rest));
        relay.flush(&mut screen);
        tap.run(&mut screen, b"");
        Some(Rebuilt { screen, relay, tap: Some(tap) })
    }
}
