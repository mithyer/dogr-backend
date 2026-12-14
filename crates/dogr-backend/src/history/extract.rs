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
}

impl Extractor {
    /// Start extracting a screen from its top row, and keep growing the screen from pulling rows back out of
    /// scrollback (an exported row must not return to the active screen).
    ///
    /// * `screen` - a screen on its primary buffer.
    ///
    /// Returns `None` when the screen cannot track a row.
    pub fn new(screen: &mut Screen) -> Option<Extractor> {
        screen.set_resize_pull_scrollback(false);
        Some(Extractor { mark: screen.track_row(screen.scrollback_rows())?, pending: 0, was_alt: false })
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
