//! Checkpoint payloads: short VT programs that rebuild a screen on a fresh terminal of the same size.
//!
//! A checkpoint must cost time proportional to the screen and the few scrollback rows that still wait to be
//! exported, never to the whole scrollback, because it is taken under the core lock every few hundred KiB of output.
//! [`Terminal::paint_with_reflow`] cannot do that job: on the alternate screen it snapshots and restores the entire
//! scrollback, and its non-wrapping branch pushes one blank row too many into scrollback, which would shift the
//! place of the exported-rows mark.

use super::{Terminal, ffi, strip};
use std::cell::Cell;

thread_local! {
    /// How many snapshots this thread has taken, so a test can prove a path never takes one.
    static SNAPSHOTS: Cell<u64> = const { Cell::new(0) };
}

/// Count one snapshot taken by [`Terminal::snapshot`].
pub(crate) fn count_snapshot() {
    SNAPSHOTS.with(|n| n.set(n.get() + 1));
}

/// How many [`Terminal::snapshot`] calls the current thread has made so far. For tests that check a path stays
/// cheap; the number itself means nothing.
pub fn snapshots_taken() -> u64 {
    SNAPSHOTS.with(Cell::get)
}

/// What the formatter writes for the active screen but a checkpoint must not replay: synchronized output belongs to
/// whoever was watching, the alternate-screen aliases can disagree with the screen chosen here, and autowrap off is
/// added back at the end, after the text is in.
const IGNORED: &[&[u8]] = &[b"\x1b[?2026h", b"\x1b[?47h", b"\x1b[?1047h", b"\x1b[?1049h", b"\x1b[?7l"];

impl Terminal {
    /// Bytes that rebuild the primary screen on a fresh terminal of the same size: the last `pending_rows` rows of
    /// scrollback, then the active screen with its modes, cursor and title. Soft wraps are kept, so a later resize
    /// reflows it like the original. Costs `O(screen + pending_rows)`.
    ///
    /// Call it while the primary screen is active; on the alternate screen use
    /// [`Terminal::checkpoint_hidden_primary`].
    ///
    /// * `pending_rows` - scrollback rows to rebuild (the ones from the exported-rows mark down to the active
    ///   screen). Cut to what the scrollback holds. They end up as exactly that many scrollback rows, no more.
    ///
    /// Returns the bytes, or nothing on the alternate screen.
    // TEST: checkpoint/tests.rs[a_checkpoint_rebuilds_the_screen_its_modes_and_its_cursor, pending_rows_come_back_as_exactly_that_many_scrollback_rows]
    pub fn checkpoint_primary(&self, pending_rows: u32) -> Vec<u8> {
        if self.alt_screen() {
            return Vec::new();
        }
        let mut out = b"\x1b[?7h".to_vec();
        let pending = pending_rows.min(self.history_rows());
        if pending > 0 {
            out.extend(self.checkpoint_scrollback(pending));
        }
        out.extend(self.checkpoint_screen());
        out
    }

    /// Like [`Terminal::checkpoint_primary`], for a terminal whose primary screen is hidden behind the alternate one.
    /// The formatter only sees the active screen, so this works on a copy: one snapshot and restore of the whole
    /// terminal. Take it once per alternate-screen session (the primary screen does not change while it is
    /// active) and keep the bytes.
    ///
    /// * `pending_rows` - as for `checkpoint_primary`, counted on the primary screen.
    ///
    /// Returns the bytes, or `None` when the copy fails.
    // TEST: checkpoint/tests.rs[a_checkpoint_on_the_alternate_screen_rebuilds_both_screens_without_a_snapshot, hidden_primary_checkpoint_under_mode_47_preserves_primary_cursor, the_cursor_a_hidden_primary_gets_back_is_the_one_the_way_in_left_for_it]
    pub fn checkpoint_hidden_primary(&self, pending_rows: u32) -> Option<Vec<u8>> {
        if !self.alt_screen() {
            return Some(self.checkpoint_primary(pending_rows));
        }
        let snapshot = self.snapshot()?;
        let mut primary = Self::restore(&snapshot, usize::MAX)?;
        // CAN drops a half-received escape sequence, then leave the alternate screen the way it was entered. Only
        // 1049 saved the cursor on the way in and puts it back on the way out; leaving a screen entered with 47 or
        // 1047 that way would restore a cursor nobody saved, which is the top left corner.
        let leave: &[u8] = if self.dec_mode(1049) {
            b"\x18\x1b[?1049l"
        } else if self.dec_mode(1047) {
            b"\x18\x1b[?1047l"
        } else if self.dec_mode(47) {
            b"\x18\x1b[?47l"
        } else {
            b"\x18\x1b[?1049l"
        };
        primary.write(leave);
        Some(primary.checkpoint_primary(pending_rows))
    }

    /// Bytes that put the alternate screen on top of a terminal rebuilt by `checkpoint_primary`. Costs
    /// `O(screen)`, takes no snapshot.
    ///
    /// Returns the bytes, or nothing when the primary screen is the active one.
    // TEST: checkpoint/tests.rs[a_checkpoint_on_the_alternate_screen_rebuilds_both_screens_without_a_snapshot]
    pub fn checkpoint_alt(&self) -> Vec<u8> {
        if !self.alt_screen() {
            return Vec::new();
        }
        let mut out = Self::checkpoint_alt_blank();
        out.extend(self.checkpoint_screen());
        out
    }

    /// Bytes that switch a terminal rebuilt by `checkpoint_primary` to an empty alternate screen: for a checkpoint
    /// that knows the program is on the alternate screen but could not store what it painted there.
    ///
    /// The primary screen's pen, margins and charsets must not leak into the alternate one, and autowrap is on again
    /// because the soft reset turns it off.
    // TEST: dogr-backend history/tap/tests.rs[a_run_restored_inside_an_unpainted_alternate_screen_replays_into_the_alternate_screen]
    pub fn checkpoint_alt_blank() -> Vec<u8> {
        b"\x1b[?1049h\x1b[!p\x1b[?7h".to_vec()
    }

    /// The last `pending` rows of scrollback (at least one, at most what it holds), left in the terminal's own
    /// scrollback and the screen blank below them.
    fn checkpoint_scrollback(&self, pending: u32) -> Vec<u8> {
        let (cols, rows) = self.size();
        let available = self.history_rows();
        let from = available - pending;
        // A line that is still growing wraps from the last scrollback row into the first active row. The selection
        // then runs to that row's first cell, so the formatter joins the whole line, and that row stays on the
        // screen for the screen text to continue.
        let wraps_into_screen = self.continues_wrap(ffi::POINT_ACTIVE, 0);
        let end = if wraps_into_screen {
            self.grid_ref(ffi::POINT_ACTIVE, 0, 0)
        } else {
            self.grid_ref(ffi::POINT_HISTORY, cols.saturating_sub(1), available - 1)
        };
        let Some((start, end)) = self.grid_ref(ffi::POINT_HISTORY, 0, from).zip(end) else { return Vec::new() };
        let selection = ffi::Selection { start, end, rectangle: false };
        let mut out = self.format_with(ffi::FORMAT_VT, Some(&selection), false, true);
        out.extend(b"\x1b[0m\r");
        // Scroll exactly the rows printed into scrollback: `rows` newlines move the last one off a full screen,
        // and one fewer keeps the continuation row at the top. One more would push a blank row in as well.
        let newlines = if wraps_into_screen { rows.saturating_sub(1) } else { rows };
        out.extend_from_slice(&b"\n".repeat(newlines as usize));
        out.extend(b"\x1b[H");
        out
    }

    /// The active screen with its modes, cursor and title.
    fn checkpoint_screen(&self) -> Vec<u8> {
        let (cols, rows) = self.size();
        let last = (cols.saturating_sub(1), rows.saturating_sub(1) as u32);
        let mut out = Vec::new();
        if let Some(selection) = self.select(ffi::POINT_ACTIVE, (0, 0), last) {
            out.extend(strip(&self.format_with(ffi::FORMAT_VT, Some(&selection), true, true), IGNORED));
        }
        if !self.dec_mode(7) {
            out.extend(b"\x1b[?7l");
        }
        let title = self.title();
        if !title.is_empty() {
            out.extend(format!("\x1b]2;{title}\x1b\\").as_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests;
