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

/// Where the first row that is not exported yet sits relative to the active screen. A checkpoint stores it, so a
/// screen rebuilt from the checkpoint gets its mark back (`Extractor::placed`).
// TEST: history/extract/tests.rs[the_placement_of_the_mark_survives_a_rebuilt_screen]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    /// How many scrollback rows, counted up from the active screen, are not exported yet.
    pub pending_rows: u32,
    /// When none are: the active-screen row where export continues.
    pub ref_row: u32,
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
    /// The last row painted above a mark that started at the cursor, when that row sits in scrollback: the old
    /// screen of a restored terminal pushed up (Windows, `kept.rs`) leaves the mark at the top of the active screen,
    /// where its position no longer tells that unstored rows are above it. Follows the row until scrollback loses it.
    painted: Option<TrackedRef>,
    /// The end of the last output when it stopped inside `CSI 3J` or `RIS`, so the next output completes it.
    carry: Vec<u8>,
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
        // Rows above the mark that are on the active screen show by the mark's position; only rows already in
        // scrollback need a row of their own to be remembered by.
        if row <= screen.scrollback_rows() {
            extractor.painted = row.checked_sub(1).and_then(|above| screen.track_row(above));
        }
        Some(extractor)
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
        let sb = screen.scrollback_rows();
        let row =
            if placement.pending_rows > 0 { sb.saturating_sub(placement.pending_rows) } else { sb + placement.ref_row };
        Self::at(screen, row)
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
            line.flags |= std::mem::take(&mut self.pending);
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
        if !self.carry.is_empty() {
            // The carried bytes are a strict prefix of a sequence, so a match here must end in this output.
            let mut joined = std::mem::take(&mut self.carry);
            joined.extend_from_slice(&written[..written.len().min(3)]);
            found |= has(&joined);
        }
        let open = match written {
            [.., 0x1b, b'[', b'3'] => 3,
            [.., 0x1b, b'['] => 2,
            [.., 0x1b] => 1,
            _ => 0,
        };
        self.carry.extend_from_slice(&written[written.len() - open..]);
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
        if std::mem::take(&mut self.was_alt) {
            self.pending |= flags::ALT_EXIT;
        }
        let end = screen.scrollback_rows();
        // The terminal cleared its scrollback: what is stored is no longer part of what it shows, even when no row
        // was lost (everything was exported already). The reader is told through `take_cut`.
        let cleared = self.clears(written);
        self.cut |= cleared;
        let Some(first) = screen.tracked_row(&self.mark) else {
            self.pending |= if cleared { flags::CLEAR_BOUNDARY } else { flags::GAP_BEFORE };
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
                line.flags |= std::mem::take(&mut self.pending);
                emit(line);
                rows.clear();
            }
        }
        if done > first {
            screen.move_tracked(&self.mark, done);
        }
    }
}

#[cfg(test)]
mod tests;
