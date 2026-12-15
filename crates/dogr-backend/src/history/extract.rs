//! Turns the primary screen's scrollback into stored lines.
//!
//! One tracked row marks the first row not yet exported. After the screen is fed, the extractor walks the scrollback
//! rows from that mark and emits every logical line that is complete, then moves the mark past them. The rules that
//! keep this honest (see `docs/dogr-backend/storage.md` 3.1):
//!
//! * a line is complete only when its last row does not wrap into the next, so a line still growing into the
//!   active screen waits, and a line a resize may still unwrap is never exported twice;
//! * the caller feeds the screen in small slices and runs the extractor after each, so a burst never scrolls rows
//!   out of the in-memory scrollback unseen;
//! * a mark that lost its row (scrollback pruned, `CSI 3J`, `RIS`) is a gap, not a crash: the mark goes to the top
//!   of the active screen and the next line carries `CLEAR_BOUNDARY` or `GAP_BEFORE`;
//! * the alternate screen is never exported; leaving it is recorded as `ALT_EXIT` on the next line.

use super::line::encode;
use super::{Line, flags};
use ghostty_vt::{Terminal as Screen, TrackedRef};
use serde::{Deserialize, Serialize};

/// Where the first row that is not exported yet sits relative to the active screen. A checkpoint stores it, so a
/// screen rebuilt from the checkpoint gets its mark back (`Extractor::placed`).
// TEST: history/extract/tests.rs[the_placement_of_the_mark_survives_a_rebuilt_screen]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    /// How many scrollback rows, counted up from the active screen, are not exported yet.
    pub pending_rows: u32,
    /// When none are: the active-screen row where export continues.
    pub ref_row: u32,
}

/// What an extractor knows that a snapshot of its screen does not hold, kept across a planned restart so the new core
/// goes on exactly where the old one stopped (`Extractor::carried`, `Extractor::continued`).
// TEST: history/extract/tests.rs[a_carried_mark_lands_where_it_was_on_the_restored_screen_also_behind_the_alternate_one]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carried {
    /// Where the first unexported row is on the primary screen. When the program is on the alternate screen: where it
    /// was when the program left the primary one.
    pub place: Placement,
    /// Rows painted before the extractor began (a restored old screen and its banner) are above the mark.
    pub painted: bool,
    /// Flags the next line carries that no line has taken yet (a gap, a boundary, an alternate-screen exit).
    pub flags: u16,
    /// The program is on the alternate screen.
    pub alt: bool,
}

/// The extractor of one terminal.
// TEST: history/extract/tests.rs
pub struct Extractor {
    /// The first row of the primary screen that is not exported yet.
    mark: TrackedRef,
    /// Flags for the next line: a boundary, a gap or an alternate-screen exit that happened since the last one.
    pending: u16,
    /// The alternate screen was active at the last run.
    was_alt: bool,
    /// `finish` ran: the screen's rows are exported and no more are taken.
    finished: bool,
    /// A boundary was set since `take_cut` was last asked: the history must hide what is stored so far.
    cut: bool,
    /// The last row painted above a mark that started at the cursor: the old screen of a restored terminal, which is
    /// display only. Pushed up into scrollback (Windows, `kept.rs`) or scrolled there by output (Unix), it leaves the
    /// mark where its position no longer tells that unstored rows are above it. Follows the row until scrollback
    /// loses it.
    painted: Option<TrackedRef>,
    /// The end of the last output when it stopped inside `CSI 3J` or `RIS`, so the next output completes it.
    carry: Vec<u8>,
    /// A screen restored while the program is on the alternate screen hides the primary one, where no row can be
    /// tracked: the mark is placed from this when the program leaves (`run`). Until then `mark` points nowhere useful.
    unplaced: Option<Carried>,
}

impl Extractor {
    /// Start extracting a screen from the top of its active screen, so whatever is in its scrollback is never
    /// exported. Growing the screen no longer pulls rows back out of scrollback (an exported row must not return to
    /// the active screen).
    ///
    /// * `screen` - a screen on its primary buffer.
    ///
    /// Returns `None` when the screen cannot track a row.
    pub fn new(screen: &mut Screen) -> Option<Extractor> {
        Self::at(screen, screen.scrollback_rows())
    }

    /// Start extracting at the oldest row the screen holds, so everything in it is exported as it completes.
    ///
    /// * `screen` - a screen on its primary buffer.
    ///
    /// Returns `None` when the screen cannot track a row.
    pub fn origin(screen: &mut Screen) -> Option<Extractor> {
        Self::at(screen, 0)
    }

    /// Start extracting at the cursor row: everything painted above it (a restored old screen and its banner) is
    /// display only and never exported. Nothing is exported until output scrolls the cursor row into scrollback.
    ///
    /// * `screen` - a screen on its primary buffer.
    ///
    /// Returns `None` when the screen cannot track a row.
    // TEST: history/extract/tests.rs[rows_painted_above_a_mark_at_the_cursor_are_seen_until_scrollback_loses_them]
    pub fn at_cursor(screen: &mut Screen) -> Option<Extractor> {
        let row = screen.cursor_screen_row();
        let mut extractor = Self::at(screen, row)?;
        extractor.note_painted(screen);
        Some(extractor)
    }

    /// Remember the row just above the mark as one painted before the extractor began, by a row of its own: output
    /// that scrolls the mark into scrollback takes the painted rows along, and then only this row tells that unstored
    /// rows are above the mark. Holds on the active screen (Unix) and in scrollback (Windows) alike.
    ///
    /// * `screen` - the screen the extractor runs on, on its primary buffer.
    // TEST: tests/history_audit.rs[unix_kept_restore_screen_read_keeps_banner_while_in_scrollback]
    fn note_painted(&mut self, screen: &mut Screen) {
        self.painted =
            screen.tracked_row(&self.mark).and_then(|row| row.checked_sub(1)).and_then(|above| screen.track_row(above));
    }

    /// Whether rows painted before this extractor began are still in scrollback above the mark. They are display
    /// only: never exported, so the stored lines do not hold them.
    ///
    /// * `screen` - the screen the extractor runs on.
    // TEST: history/extract/tests.rs[rows_painted_above_a_mark_at_the_cursor_are_seen_until_scrollback_loses_them]
    pub fn painted_above(&self, screen: &Screen) -> bool {
        self.painted.as_ref().is_some_and(|row| screen.tracked_row(row).is_some())
    }

    /// Continue on a screen restored from a snapshot of one this extractor had run on: every complete line was
    /// exported, so the mark goes back to where the unfinished line that straddles the scrollback edge starts.
    ///
    /// * `screen` - the restored screen.
    ///
    /// Returns `None` when the screen cannot track a row.
    pub fn resume(screen: &mut Screen) -> Option<Extractor> {
        let mut row = screen.scrollback_rows();
        while row > 0 && screen.row_wraps(row - 1) == Some(true) {
            row -= 1;
        }
        Self::at(screen, row)
    }

    /// Continue on a screen rebuilt from a checkpoint: the mark goes where `placement` said it was.
    ///
    /// * `screen` - the rebuilt screen, on its primary buffer, holding exactly the scrollback the checkpoint carried.
    /// * `placement` - what [`Extractor::placement`] returned when the checkpoint was taken.
    ///
    /// Returns `None` when the screen cannot track a row.
    // TEST: history/extract/tests.rs[the_placement_of_the_mark_survives_a_rebuilt_screen]
    pub fn placed(screen: &mut Screen, placement: Placement) -> Option<Extractor> {
        Self::at(screen, row_of(screen, placement))
    }

    /// What to keep of this extractor across a planned restart: the screen's snapshot holds the rows, not the mark.
    ///
    /// * `screen` - the screen the extractor runs on, as it is snapshotted.
    /// * `entry` - where the mark was when the program left the primary screen (`Tap`'s note of it). Read only on the
    ///   alternate screen, which hides the rows the mark is counted in.
    ///
    /// Returns `None` on the alternate screen when that place is not known.
    // TEST: history/extract/tests.rs[a_carried_mark_lands_where_it_was_on_the_restored_screen_also_behind_the_alternate_one]
    pub fn carried(&self, screen: &Screen, entry: Option<Placement>) -> Option<Carried> {
        let alt = screen.alt_screen();
        let place = if alt { entry? } else { self.placement(screen) };
        // A mark still waiting for the program to leave the alternate screen has no painted row of its own yet.
        let painted = self.unplaced.map_or_else(|| self.painted_above(screen), |c| c.painted);
        Some(Carried { place, painted, flags: self.pending, alt })
    }

    /// Continue on a screen restored from a snapshot, from what `carried` kept. On the alternate screen the mark waits
    /// for the program to leave it, because the primary screen behind cannot hold a tracked row until then.
    ///
    /// * `screen` - the restored screen.
    /// * `carried` - what the old extractor kept.
    ///
    /// Returns `None` when the screen cannot track a row.
    // TEST: history/extract/tests.rs[a_carried_mark_lands_where_it_was_on_the_restored_screen_also_behind_the_alternate_one]
    pub fn continued(screen: &mut Screen, carried: Carried) -> Option<Extractor> {
        let mut extractor = if carried.alt && screen.alt_screen() {
            let mut extractor = Self::at(screen, 0)?;
            extractor.unplaced = Some(carried);
            extractor.was_alt = true;
            extractor
        } else {
            let mut extractor = Self::placed(screen, carried.place)?;
            if carried.painted {
                extractor.note_painted(screen);
            }
            extractor
        };
        extractor.pending = carried.flags;
        Some(extractor)
    }

    /// The primary screen behind the alternate one was reshaped (a resize reflowed it), so the place a restored mark is
    /// waiting for means nothing any more: it will go to the top of the active screen, and the next line says that
    /// lines may be missing before it. Does nothing for a mark that is placed.
    // TEST: history/extract/tests.rs[a_carried_mark_lands_where_it_was_on_the_restored_screen_also_behind_the_alternate_one]
    pub fn lose_place(&mut self) {
        if let Some(carried) = &mut self.unplaced {
            carried.place = Placement::default();
            self.pending |= flags::GAP_BEFORE;
        }
    }

    /// Put the mark where a restored screen said it was, now that the primary screen shows.
    fn place(&mut self, screen: &mut Screen, carried: Carried) {
        let at = row_of(screen, carried.place);
        if !screen.move_tracked(&self.mark, at) {
            // The row is gone: start at the top of the active screen, and say lines may be missing.
            self.pending |= flags::GAP_BEFORE;
            let top = screen.scrollback_rows();
            screen.move_tracked(&self.mark, top);
        }
        if carried.painted {
            self.note_painted(screen);
        }
    }

    /// The extractor for the primary screen hidden behind the alternate one, when the terminal ends there: it takes
    /// over what waits for the next line, so the first row it exports carries it.
    ///
    /// * `primary` - a screen rebuilt from the hidden primary screen (as a checkpoint holds it), on its primary buffer.
    /// * `placement` - where the unexported rows were when the program left for the alternate screen.
    ///
    /// Returns `None` when the screen cannot track a row.
    // TEST: tests/history_audit.rs[exiting_while_on_alt_screen_preserves_unexported_primary_lines]
    pub fn behind(&mut self, primary: &mut Screen, placement: Placement) -> Option<Extractor> {
        let mut behind = Self::placed(primary, placement)?;
        behind.pending = std::mem::take(&mut self.pending);
        Some(behind)
    }

    fn at(screen: &mut Screen, row: u32) -> Option<Extractor> {
        screen.set_resize_pull_scrollback(false);
        Some(Extractor {
            mark: screen.track_row(row)?,
            pending: 0,
            was_alt: false,
            finished: false,
            cut: false,
            painted: None,
            carry: Vec::new(),
            unplaced: None,
        })
    }

    /// The screen row where text that is not exported yet begins, or `None` when the mark was lost.
    ///
    /// * `screen` - the screen the extractor runs on.
    pub fn row(&self, screen: &Screen) -> Option<u32> {
        screen.tracked_row(&self.mark)
    }

    /// Where the mark sits now. Call it while the screen is on its primary buffer: the alternate one hides the rows.
    ///
    /// * `screen` - the screen the extractor runs on.
    // TEST: history/extract/tests.rs[the_placement_of_the_mark_survives_a_rebuilt_screen]
    pub fn placement(&self, screen: &Screen) -> Placement {
        let sb = screen.scrollback_rows();
        match screen.tracked_row(&self.mark) {
            Some(row) if row < sb => Placement { pending_rows: sb - row, ref_row: 0 },
            Some(row) => Placement { pending_rows: 0, ref_row: row - sb },
            // A lost mark goes to the top of the active screen at the next run (see the module doc).
            None => Placement::default(),
        }
    }

    /// Say that the lines before the next one are missing from the store (a screen rebuilt from replay).
    pub fn mark_gap(&mut self) {
        self.pending |= flags::GAP_BEFORE;
    }

    /// Say that what came before the next line is not part of what the terminal shows any more (a new program
    /// replaced the old one and its screen was not kept): reads stop at this line.
    pub fn mark_cut(&mut self) {
        self.pending |= flags::CLEAR_BOUNDARY;
        self.cut = true;
    }

    /// Say that the program is on the alternate screen, which this extractor did not see (a screen rebuilt from a
    /// checkpoint taken there): the next line after it carries `ALT_EXIT`.
    pub fn enter_alt(&mut self) {
        self.was_alt = true;
    }

    /// Whether a boundary was set (by `mark_cut`, `CSI 3J` or `RIS`) since this was last asked.
    ///
    /// Returns true once per boundary: the caller then cuts the history, so reads stop at the boundary at once
    /// instead of when the next line is stored.
    pub fn take_cut(&mut self) -> bool {
        std::mem::take(&mut self.cut)
    }

    /// End of the terminal: export the lines still on the screen, from the mark down to the last row with text.
    /// Does nothing on the alternate screen, which is never exported, or when called again.
    ///
    /// * `screen` - the screen the terminal ends with.
    /// * `emit` - receives each line, once, in order.
    pub fn finish(&mut self, screen: &mut Screen, emit: &mut impl FnMut(Line)) {
        if self.finished {
            return;
        }
        self.run(screen, b"", emit);
        self.finished = true;
        if screen.alt_screen() {
            return;
        }
        let Some(first) = screen.tracked_row(&self.mark) else { return };
        let end = screen.scrollback_rows() + u32::from(screen.size().1);
        let (mut lines, mut group) = (Vec::new(), Vec::new());
        for y in first..end {
            let Some(row) = screen.read_row(y) else { break };
            let wraps = row.wrap;
            group.push(row);
            if !wraps {
                lines.push(encode(&group));
                group.clear();
            }
        }
        if !group.is_empty() {
            lines.push(encode(&group));
        }
        // Blank rows under the text are the rest of the screen, not lines the program printed.
        while lines.last().is_some_and(|l| l.flags & flags::EMPTY != 0) {
            lines.pop();
        }
        for mut line in lines {
            line.flags |= std::mem::take(&mut self.pending) | cluster_flag(screen, &line);
            emit(line);
        }
    }

    /// Whether the output holds `CSI 3J` or `RIS`, also when it is split from the end of the previous output.
    ///
    /// * `written` - the bytes just written to the screen.
    fn clears(&mut self, written: &[u8]) -> bool {
        if written.is_empty() {
            return false; // nothing arrived: a half sequence is still waiting for its end
        }
        let has = |b: &[u8]| b.windows(4).any(|w| w == b"\x1b[3J") || b.windows(2).any(|w| w == b"\x1bc");
        let mut found = has(written);
        let carried = std::mem::take(&mut self.carry);
        if !carried.is_empty() {
            // The carried bytes are a strict prefix of a sequence, so a match across the join must end in this output.
            let mut joined = carried.clone();
            joined.extend_from_slice(&written[..written.len().min(3)]);
            found |= has(&joined);
        }
        // What is still open is read from the carried bytes and the end of this output together: a sequence cut into
        // three reads (`ESC [`, `3`, `J`) is still open after the middle one, whose bytes alone (`3`) do not show it.
        // TEST: history/extract/tests.rs[csi_3j_split_across_three_chunks_triggers_cut_and_clear_boundary]
        let mut tail = carried;
        tail.extend_from_slice(&written[written.len().saturating_sub(3)..]);
        let open = match tail.as_slice() {
            [.., 0x1b, b'[', b'3'] => 3,
            [.., 0x1b, b'['] => 2,
            [.., 0x1b] => 1,
            _ => 0,
        };
        self.carry.extend_from_slice(&tail[tail.len() - open..]);
        found
    }

    /// Export what the last bytes pushed into scrollback.
    ///
    /// * `screen` - the screen the bytes were just written to.
    /// * `written` - those bytes: a lost mark is a `CLEAR_BOUNDARY` when they hold `CSI 3J` or `RIS`.
    /// * `emit` - receives each complete line, once, in order.
    pub fn run(&mut self, screen: &mut Screen, written: &[u8], emit: &mut impl FnMut(Line)) {
        if screen.alt_screen() {
            self.was_alt = true;
            return;
        }
        if let Some(carried) = self.unplaced.take() {
            self.place(screen, carried);
        }
        if std::mem::take(&mut self.was_alt) {
            self.pending |= flags::ALT_EXIT;
        }
        let end = screen.scrollback_rows();
        // The terminal cleared its scrollback: what is stored is no longer part of what it shows, even when no row
        // was lost (everything was exported already). The reader is told through `take_cut`.
        let cleared = self.clears(written);
        self.cut |= cleared;
        if cleared {
            // The line that follows starts what the terminal shows now, also when the mark survived the clear (it was
            // on the active screen) and nothing was lost.
            // TEST: history/extract/tests.rs[csi_3j_with_mark_on_active_screen_sets_clear_boundary_on_next_line]
            self.pending |= flags::CLEAR_BOUNDARY;
        }
        let Some(first) = screen.tracked_row(&self.mark) else {
            if !cleared {
                self.pending |= flags::GAP_BEFORE;
            }
            screen.move_tracked(&self.mark, end);
            return;
        };
        // Find where the last complete line ends, reading only row flags.
        let mut done = first;
        for y in first..end {
            if screen.row_wraps(y) == Some(false) {
                done = y + 1;
            }
        }
        let mut rows = Vec::new();
        for y in first..done {
            let Some(row) = screen.read_row(y) else { return };
            let wraps = row.wrap;
            rows.push(row);
            if !wraps {
                let mut line = encode(&rows);
                line.flags |= std::mem::take(&mut self.pending) | cluster_flag(screen, &line);
                emit(line);
                rows.clear();
            }
        }
        if done > first {
            screen.move_tracked(&self.mark, done);
        }
    }
}

/// The flag that says a line was read from a screen that does not cluster graphemes.
///
/// * `screen` - the screen the line was read from.
/// * `line` - the line just encoded.
///
/// Returns [`flags::NO_CLUSTER`] when mode 2027 is off and the text has anything outside ASCII (an ASCII cell is the
/// same either way), else 0. The mode is read when the line is exported, not when it was printed: a program that
/// switches it in the middle of a screenful gets the last setting for all of it.
// TEST: history/extract/tests.rs[a_line_read_with_clustering_off_says_so]
fn cluster_flag(screen: &Screen, line: &Line) -> u16 {
    if !screen.dec_mode(2027) && !line.text.is_ascii() { flags::NO_CLUSTER } else { 0 }
}

/// The screen row a placement points at on a screen holding exactly the scrollback it was counted against.
///
/// * `screen` - the screen, on its primary buffer.
/// * `place` - what [`Extractor::placement`] returned.
fn row_of(screen: &Screen, place: Placement) -> u32 {
    let sb = screen.scrollback_rows();
    if place.pending_rows > 0 { sb.saturating_sub(place.pending_rows) } else { sb + place.ref_row }
}

#[cfg(test)]
mod tests;
