//! One terminal's history, fed from its output.
//!
//! A [`Tap`] owns the terminal's [`History`] and its [`Extractor`]. Output goes in through [`Tap::feed`], which cuts it
//! into small slices and exports after each one, so no burst scrolls rows out of the in-memory scrollback unseen.

use super::ckpt::{Ckpt, Kind};
use super::extract::{Carried, Placement};
use super::{Extractor, History};
use crate::relay::Relay;
use ghostty_vt::Terminal as Screen;
use std::io;
use std::sync::Arc;

/// Output is given to the screen in slices of at most this many bytes, with an export after each. A slice can push
/// at most this many rows out of scrollback, far fewer than any scrollback holds.
const SLICE: usize = 512;

/// A checkpoint is taken after this many bytes of output, so a crash replays at most this much (plus what the
/// holder keeps). The holder keeps 1 MiB, so a few of these fit in it.
const CADENCE_BYTES: u64 = 256 * 1024;

/// Where a tap starts on its screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// The oldest row the screen holds: everything in it is exported (a new terminal, or a screen restored where no
    /// history exists yet).
    Origin,
    /// The top of the active screen: whatever is in scrollback is not exported (a screen rebuilt by replay, whose
    /// scrollback may already be stored).
    Top,
    /// A screen restored from a snapshot of one this history already ran on: continue exactly where it stopped.
    Resume,
    /// The cursor row: what is painted above it (a restored old screen and its banner) is display only.
    Cursor,
    /// A screen rebuilt from a checkpoint: the first unexported row is where the checkpoint says.
    Placed(Placement),
    /// A screen restored from the snapshot of a planned restart, with what the old tap kept (`Tap::carried`): the
    /// first unexported row, the old screen above it and the alternate screen are as they were.
    Carried(Carried),
}

/// The history of one terminal and the extractor that fills it.
// TEST: history/tap/tests.rs
pub struct Tap {
    extractor: Extractor,
    history: Arc<History>,
    /// Where in the holder's raw output the screen has been fed up to, bytes held back by the relay included.
    raw_offset: u64,
    /// Bytes of output since the last checkpoint was handed over.
    since: u64,
    /// Where the unexported rows were the last time the screen was on its primary buffer; the alternate screen hides
    /// them. `None` when the program entered the alternate screen inside one unsliced run, so the placement from
    /// before it is not known and no checkpoint is taken until the program leaves.
    entry: Option<Placement>,
    /// The alternate screen was active at the last run.
    in_alt: bool,
    /// The primary screen hidden behind the alternate one, rebuilt once per alternate session.
    hidden: Hidden,
}

/// The payload of the primary screen behind the alternate one. Building it takes a snapshot of the whole screen,
/// scrollback included, so it is built once and every checkpoint during the session reuses it.
enum Hidden {
    /// Not built yet in this alternate session.
    Unknown,
    Built(Box<HiddenPrimary>),
    /// The snapshot failed: no checkpoint until the program leaves the alternate screen (retrying would cost a
    /// snapshot every time).
    Failed,
}

/// The hidden primary screen and the size it was taken at.
struct HiddenPrimary {
    payload: Vec<u8>,
    cols: u16,
    rows: u16,
}

impl Tap {
    /// Start extracting from `screen` into `history`.
    ///
    /// * `history` - the terminal's history, opened by the caller (it outlives the screen).
    /// * `screen` - the terminal's screen, on its primary buffer.
    /// * `start` - where on the screen extraction begins.
    /// * `gap` - lines may be missing right before the next one (a screen rebuilt from replay or a new process).
    ///
    /// Returns an error when the screen cannot track a row.
    pub fn new(history: Arc<History>, screen: &mut Screen, start: Start, gap: bool) -> io::Result<Tap> {
        let extractor = match start {
            Start::Origin => Extractor::origin(screen),
            Start::Top => Extractor::new(screen),
            Start::Resume => Extractor::resume(screen),
            Start::Cursor => Extractor::at_cursor(screen),
            Start::Placed(place) => Extractor::placed(screen, place),
            Start::Carried(carried) => Extractor::continued(screen, carried),
        }
        .ok_or_else(|| io::Error::other("the screen cannot track a row"))?;
        // On the alternate screen the rows the mark is counted in are hidden: the place before the switch is the one
        // the old tap kept.
        let behind = match start {
            Start::Carried(carried) if carried.alt && screen.alt_screen() => Some(carried.place),
            _ => None,
        };
        let entry = Some(behind.unwrap_or_else(|| extractor.placement(screen)));
        let mut tap = Tap {
            extractor,
            history,
            raw_offset: 0,
            since: 0,
            entry,
            in_alt: behind.is_some(),
            hidden: Hidden::Unknown,
        };
        if gap {
            tap.extractor.mark_gap();
        }
        Ok(tap)
    }

    /// Rebuild a terminal from a checkpoint after a crash: its screen, and a tap that continues the history where the
    /// checkpoint stood. The caller has cut the history back to `ckpt.committed_next_seq` and then gives the
    /// returned tap the holder's output from `ckpt.holder_raw_offset` on, which exports the lines the cut removed.
    ///
    /// * `history` - the terminal's history, whose next seq is `ckpt.committed_next_seq`.
    /// * `ckpt` - the checkpoint to start from.
    /// * `scrollback` - bytes of scrollback the new screen keeps.
    /// * `cols`, `rows` - the holder's terminal size now, which may differ from the checkpoint's.
    ///
    /// Returns the screen and the tap, or an error when the screen cannot track a row.
    // TEST: history/tap/tests.rs[a_run_restored_from_any_checkpoint_has_the_lines_and_the_screen_of_the_live_run, a_run_restored_after_a_resize_the_checkpoint_missed_reflows_with_its_mark, a_run_restored_inside_an_unpainted_alternate_screen_replays_into_the_alternate_screen]
    pub fn restore(
        history: Arc<History>,
        ckpt: &Ckpt,
        scrollback: usize,
        cols: u16,
        rows: u16,
    ) -> io::Result<(Screen, Tap)> {
        let mut screen = Screen::new(ckpt.cols, ckpt.rows, scrollback);
        let (primary, alt) = ckpt.payload.split_at((ckpt.primary_len as usize).min(ckpt.payload.len()));
        screen.write(primary);
        // The mark goes in while the primary screen shows: the alternate one has no scrollback to place it in.
        let place = Placement { pending_rows: ckpt.pending_rows, ref_row: ckpt.ref_row };
        let mut tap = Tap::new(history, &mut screen, Start::Placed(place), false)?;
        if ckpt.alt_screen {
            // A checkpoint taken after a resize inside the alternate screen holds the primary screen alone. The
            // program is still on the alternate one, so the replay must land there, not in the history.
            let blank = Screen::checkpoint_alt_blank();
            screen.write(if ckpt.alt_painted { alt } else { &blank });
            tap.in_alt = screen.alt_screen();
            if tap.in_alt {
                // The program left the primary screen before the checkpoint: the next line after it is an exit.
                // TEST: history/tap/tests.rs[restore_from_alt_screen_checkpoint_preserves_alt_exit]
                tap.extractor.enter_alt();
            }
        }
        tap.raw_offset = ckpt.holder_raw_offset;
        // After the mark is placed, so the reflow carries it along; takes no checkpoint, the replay owes none.
        if (cols, rows) != (ckpt.cols, ckpt.rows) {
            tap.reshape(&mut screen, cols, rows);
        }
        Ok((screen, tap))
    }

    /// Cut the history here: reads show nothing from before the next line, though it stays stored.
    // TEST: history/tap/tests.rs[a_cut_hides_older_lines_from_reads]
    pub fn cut(&mut self) {
        self.extractor.mark_cut();
        self.apply_cut();
    }

    /// Cut the history when the extractor saw a boundary (the terminal cleared its scrollback).
    fn apply_cut(&mut self) {
        if self.extractor.take_cut() {
            self.history.cut();
        }
    }

    /// What to keep of this tap across a planned restart, next to the snapshot of its screen.
    ///
    /// * `screen` - the terminal's screen, as it is snapshotted.
    ///
    /// Returns `None` when the program is on the alternate screen and the place before the switch is not known; the
    /// next core then starts from the top of the screen and says lines may be missing.
    // TEST: tests/history_audit.rs[server_restart_while_on_alt_screen_does_not_duplicate_primary_history, server_restart_after_kept_respawn_does_not_store_banner_or_duplicate_old_screen]
    pub fn carried(&self, screen: &Screen) -> Option<Carried> {
        self.extractor.carried(screen, self.entry)
    }

    /// The history this tap writes.
    pub fn history(&self) -> &Arc<History> {
        &self.history
    }

    /// The screen row where text that is not stored yet begins, or `None` when the mark was lost.
    pub fn live_row(&self, screen: &Screen) -> Option<u32> {
        self.extractor.row(screen)
    }

    /// The screen row where the live text begins when everything above it is in the history, so a read can put the
    /// stored lines before it. `None` when that does not hold: the mark was lost, it is below the top of the active
    /// screen, or the old screen of a restored terminal (display only, never stored) is still above it. The whole
    /// screen text is the answer then.
    ///
    /// * `screen` - the terminal's screen.
    // TEST: history/tap/tests.rs[the_stored_row_is_the_live_row_unless_a_restored_old_screen_is_still_above_it]
    pub fn stored_row(&self, screen: &Screen) -> Option<u32> {
        self.live_row(screen).filter(|row| *row <= screen.scrollback_rows() && !self.extractor.painted_above(screen))
    }

    /// Give program output to the relay and its screen in slices, exporting after each.
    ///
    /// * `relay` - the terminal's relay.
    /// * `screen` - the terminal's screen.
    /// * `bytes` - the program's output.
    ///
    /// Returns what the relay returns for the viewers: the same bytes `relay.feed(screen, bytes)` would.
    // TEST: history/tap/tests.rs[viewers_get_the_same_bytes_with_a_tap_as_without]
    pub fn feed(&mut self, relay: &mut Relay, screen: &mut Screen, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        for slice in bytes.chunks(SLICE) {
            let mut rest = slice;
            // Where the unexported rows are before a switch to the alternate screen decides what a checkpoint
            // inside the switch can rebuild. Rows may scroll earlier in the same slice, so stop right at the
            // switch (the relay writes the text before it and holds the ESC back) and note the placement there.
            // A switch back is cut too: an enter and a leave in one slice would never show the alternate screen
            // to the extractor, which then could not flag the exit.
            // The switch is run alone, so a restored screen that waits for the program to leave the alternate
            // screen (`Extractor::continued`) places its mark before anything after the switch scrolls a row.
            // TEST: history/tap/tests.rs[alt_enter_and_exit_in_one_chunk_sets_alt_exit]
            while let Some(at) = alt_switch_at(rest) {
                let (head, tail) = rest.split_at(at + 1);
                out.extend(relay.feed(screen, head));
                self.run_exact(screen, head);
                let (switch, after) = tail.split_at(switch_end(rest, at) - at - 1);
                out.extend(relay.feed(screen, switch));
                self.run_exact(screen, switch);
                rest = after;
            }
            out.extend(relay.feed(screen, rest));
            self.run_exact(screen, rest);
        }
        self.output_done(relay.held_len(), screen, bytes.len());
        out
    }

    /// Export what the bytes just written to the screen pushed into scrollback.
    ///
    /// * `screen` - the screen the bytes were written to.
    /// * `written` - those bytes.
    pub fn run(&mut self, screen: &mut Screen, written: &[u8]) {
        self.run_inner(screen, written, false);
    }

    /// [`Tap::run`] for a slice `feed` cut at alternate-screen switches: a switch inside it is the first thing in it.
    fn run_exact(&mut self, screen: &mut Screen, written: &[u8]) {
        self.run_inner(screen, written, true);
    }

    /// * `exact` - the bytes end right before any switch to the alternate screen, or hold nothing of one.
    fn run_inner(&mut self, screen: &mut Screen, written: &[u8], exact: bool) {
        let history = &self.history;
        self.extractor.run(screen, written, &mut |line| {
            history.push(line);
        });
        self.apply_cut();
        if !screen.alt_screen() {
            self.entry = Some(self.extractor.placement(screen));
            self.hidden = Hidden::Unknown;
        } else if !self.in_alt && !exact {
            // The program entered the alternate screen somewhere in these bytes, and rows may have scrolled
            // before that: where the unexported rows were at the switch is lost.
            self.entry = None;
        }
        self.in_alt = screen.alt_screen();
    }

    /// Count output that went through the screen by a path other than [`Tap::feed`], and take a checkpoint when
    /// enough went by since the last one.
    ///
    /// * `held` - bytes the relay holds back (`Relay::held_len`).
    /// * `screen` - the terminal's screen, after the bytes.
    /// * `len` - how many bytes of output were given to it.
    // TEST: history/tap/tests.rs[a_cadence_checkpoint_comes_every_256_kib_and_costs_no_snapshot]
    pub fn output_done(&mut self, held: usize, screen: &Screen, len: usize) {
        self.raw_offset += len as u64;
        self.since += len as u64;
        if self.since >= CADENCE_BYTES {
            self.capture(held, screen, Kind::Cadence);
        }
    }

    /// Where the holder's raw output is, for a tap that starts on a screen already part-way through it.
    ///
    /// * `offset` - the holder's raw offset of the end of what the screen has been given.
    pub fn set_raw_offset(&mut self, offset: u64) {
        self.raw_offset = offset;
    }

    /// Take the first checkpoint of a history that starts over (a terminal just started, or a kept one that was
    /// started again). The writer writes it before any line of the history.
    ///
    /// * `screen` - the screen as the new program will find it.
    // TEST: history/tap/tests.rs[the_epoch_checkpoint_is_on_disk_before_the_first_line]
    pub fn epoch(&mut self, screen: &Screen) {
        self.capture(0, screen, Kind::Epoch);
    }

    /// Take a checkpoint when output stopped and one is owed. The sweep calls it when the terminal has been quiet.
    ///
    /// * `held` - bytes the relay holds back (`Relay::held_len`).
    /// * `screen` - the terminal's screen.
    // TEST: history/tap/tests.rs[a_quiet_terminal_gets_a_checkpoint_only_when_output_came_since_the_last]
    pub fn quiet(&mut self, held: usize, screen: &Screen) {
        if self.since > 0 {
            self.capture(held, screen, Kind::Cadence);
        }
    }

    /// Resize the screen and take the checkpoint a resize owes. On the alternate screen the primary one behind it is
    /// reflowed by the resize, so a payload of it at the old size is kept first, and no checkpoint is taken.
    ///
    /// * `held` - bytes the relay holds back (`Relay::held_len`).
    /// * `screen` - the terminal's screen.
    /// * `cols`, `rows` - the new size.
    // TEST: history/tap/tests.rs[a_resize_inside_the_alternate_screen_keeps_the_old_size_primary_payload]
    pub fn resize(&mut self, held: usize, screen: &mut Screen, cols: u16, rows: u16) {
        self.reshape(screen, cols, rows);
        if !screen.alt_screen() {
            self.capture(held, screen, Kind::Resize);
        }
    }

    /// Resize the screen and keep what the tap knows about it true: the payload of the hidden primary screen is
    /// taken at the old size first, and the placement of the unexported rows follows the reflow.
    fn reshape(&mut self, screen: &mut Screen, cols: u16, rows: u16) {
        if screen.alt_screen() {
            self.hidden_primary(screen);
            // A mark waiting for the program to leave cannot follow the reflow of the screen behind.
            if screen.size() != (cols, rows) {
                self.extractor.lose_place();
            }
        }
        screen.resize(cols, rows);
        if !screen.alt_screen() {
            self.entry = Some(self.extractor.placement(screen));
        }
    }

    /// Build a checkpoint of the screen and hand it to the history, or do nothing when the screen cannot be
    /// rebuilt right now (no checkpoint is better than a wrong one; the older one stays).
    ///
    /// * `held` - bytes the relay holds back: replay starts before them.
    /// * `screen` - the terminal's screen.
    /// * `kind` - why it is taken.
    fn capture(&mut self, held: usize, screen: &Screen, kind: Kind) {
        let Some(ckpt) = self.build(held, screen) else { return };
        self.history.checkpoint(ckpt, kind);
        self.since = 0;
    }

    /// The checkpoint of the screen as it is: the primary screen alone, or on the alternate screen the primary one
    /// behind it and, when the size has not changed since, the alternate one painted on top.
    fn build(&mut self, held: usize, screen: &Screen) -> Option<Ckpt> {
        let (cols, rows) = screen.size();
        let holder_raw_offset = self.raw_offset.saturating_sub(held as u64);
        if !screen.alt_screen() {
            let place = self.extractor.placement(screen);
            let payload = screen.checkpoint_primary(place.pending_rows);
            return Some(Ckpt {
                cols,
                rows,
                committed_next_seq: 0,
                holder_raw_offset,
                pending_rows: place.pending_rows,
                ref_row: place.ref_row,
                alt_screen: false,
                alt_painted: false,
                primary_len: payload.len() as u32,
                payload,
            });
        }
        let entry = self.entry?;
        let hidden = self.hidden_primary(screen)?;
        let painted = (hidden.cols, hidden.rows) == (cols, rows);
        let mut payload = hidden.payload.clone();
        let primary_len = payload.len() as u32;
        if painted {
            payload.extend(screen.checkpoint_alt());
        }
        Some(Ckpt {
            cols: hidden.cols,
            rows: hidden.rows,
            committed_next_seq: 0,
            holder_raw_offset,
            pending_rows: entry.pending_rows,
            ref_row: entry.ref_row,
            alt_screen: true,
            alt_painted: painted,
            primary_len,
            payload,
        })
    }

    /// The terminal ends on the alternate screen: export the rows of the primary screen behind it that were not
    /// exported yet. They are lines the program printed before it switched; the alternate screen itself is never
    /// exported. The primary screen is rebuilt from the snapshot a checkpoint holds, as [`Tap::restore`] does.
    ///
    /// * `screen` - the terminal's last screen, on its alternate buffer.
    ///
    /// Does nothing when the placement before the switch is unknown or the snapshot failed (the rows are lost).
    // TEST: tests/history_audit.rs[exiting_while_on_alt_screen_preserves_unexported_primary_lines]
    fn export_behind_alt(&mut self, screen: &Screen) {
        let Some(entry) = self.entry else { return };
        let Some(hidden) = self.hidden_primary(screen) else { return };
        let (payload, cols, rows) = (hidden.payload.clone(), hidden.cols, hidden.rows);
        let mut primary = Screen::new(cols, rows, super::reflow::SCRATCH_BYTES);
        primary.write(&payload);
        let Some(mut behind) = self.extractor.behind(&mut primary, entry) else { return };
        let history = &self.history;
        behind.finish(&mut primary, &mut |line| {
            history.push(line);
        });
    }

    /// The payload of the primary screen behind the alternate one, built on first use in an alternate session.
    ///
    /// Returns `None` when the placement before the switch is unknown or the snapshot it needs failed.
    fn hidden_primary(&mut self, screen: &Screen) -> Option<&HiddenPrimary> {
        let entry = self.entry?;
        if matches!(self.hidden, Hidden::Unknown) {
            let (cols, rows) = screen.size();
            self.hidden = match screen.checkpoint_hidden_primary(entry.pending_rows) {
                Some(payload) => Hidden::Built(Box::new(HiddenPrimary { payload, cols, rows })),
                None => Hidden::Failed,
            };
        }
        match &self.hidden {
            Hidden::Built(hidden) => Some(hidden),
            _ => None,
        }
    }

    /// The terminal ended: export the lines still on its screen and hand everything to the writer. Its checkpoint,
    /// stored or waiting, goes: a finished terminal has no screen to rebuild, and its lines are all stored.
    ///
    /// * `screen` - the terminal's last screen.
    // TEST: history/tap/tests.rs[finishing_removes_the_checkpoint]
    pub fn finish(&mut self, screen: &mut Screen) {
        if screen.alt_screen() {
            self.export_behind_alt(screen);
        }
        let history = &self.history;
        self.extractor.finish(screen, &mut |line| {
            history.push(line);
        });
        self.history.reset_checkpoint();
        self.history.flush(true);
    }
}

/// Where the switch that [`alt_switch_at`] found at `at` ends: the index just past its `h` or `l`.
fn switch_end(bytes: &[u8], at: usize) -> usize {
    let params = &bytes[at + 3..];
    at + 3 + params.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count() + 1
}

/// Where in `bytes` the first complete `CSI ? … h` or `CSI ? … l` that switches to or from the alternate screen
/// (mode 47, 1047 or 1049) begins.
fn alt_switch_at(bytes: &[u8]) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = bytes[from..].iter().position(|b| *b == 0x1b) {
        let at = from + i;
        if let Some(params) = bytes[at..].strip_prefix(b"\x1b[?") {
            let len = params.iter().take_while(|b| b.is_ascii_digit() || **b == b';').count();
            let switches = params[..len].split(|b| *b == b';').any(|p| matches!(p, b"47" | b"1047" | b"1049"));
            if matches!(params.get(len), Some(b'h' | b'l')) && switches {
                return Some(at);
            }
        }
        from = at + 1;
    }
    None
}

#[cfg(test)]
mod tests;
