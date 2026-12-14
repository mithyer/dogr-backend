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

    /// Start extracting at the cursor row: everything painted above it (a restored old screen and its banner) is
    /// display only and never exported. Nothing is exported until output scrolls the cursor row into scrollback.
    ///
    /// * `screen` - a screen on its primary buffer.
    ///
    /// Returns `None` when the screen cannot track a row.
    pub fn at_cursor(screen: &mut Screen) -> Option<Extractor> {
        Self::at(screen, screen.cursor_screen_row())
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

    fn at(screen: &mut Screen, row: u32) -> Option<Extractor> {
        screen.set_resize_pull_scrollback(false);
        Some(Extractor { mark: screen.track_row(row)?, pending: 0, was_alt: false, finished: false })
    }

    /// The screen row where text that is not exported yet begins, or `None` when the mark was lost.
    ///
    /// * `screen` - the screen the extractor runs on.
    pub fn row(&self, screen: &Screen) -> Option<u32> {
        screen.tracked_row(&self.mark)
    }

    /// Say that the lines before the next one are missing from the store (a screen rebuilt from replay).
    pub fn mark_gap(&mut self) {
        self.pending |= flags::GAP_BEFORE;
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
        let Some(first) = screen.tracked_row(&self.mark) else {
            let cleared = written.windows(4).any(|w| w == b"\x1b[3J") || written.windows(2).any(|w| w == b"\x1bc");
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
