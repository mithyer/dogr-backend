//! The lines that are not stored yet: what the primary screen still holds below the extractor's mark.

use super::{Stored, line};
use ghostty_vt::Terminal as Screen;

/// The lines of the screen from `from_row` to its last row, in the stored form.
///
/// The extractor stores a line when it scrolls out of the active screen, so these are the lines it has not stored yet:
/// the rows that scrolled away but are still waiting for the rest of their line, the active screen, and its blank rows
/// below the text. Those blank rows count as lines (one empty row each), so the newest rows of a page are the screen's
/// own rows and a viewer that follows the terminal counts rows from the same bottom.
///
/// * `screen` - a screen on its primary buffer.
/// * `from_row` - the first row, counted from the oldest row the screen holds (the extractor's mark).
/// * `first_seq` - the seq the first line gets: the next seq of the terminal's history.
///
/// Returns the lines; rows that wrap into the next one are one line.
// TEST: history/live/tests.rs
pub fn live_lines(screen: &Screen, from_row: u32, first_seq: u64) -> Vec<Stored> {
    let last = screen.scrollback_rows() + u32::from(screen.size().1);
    let mut out = Vec::new();
    let mut rows = Vec::new();
    for y in from_row..last {
        let Some(row) = screen.read_row(y) else { break };
        let ends = !row.wrap;
        rows.push(row);
        if ends {
            out.push(stored(first_seq + out.len() as u64, &rows));
            rows.clear();
        }
    }
    // A last row that still wraps is a line the screen cannot continue: the rows it has are the line.
    if !rows.is_empty() {
        out.push(stored(first_seq + out.len() as u64, &rows));
    }
    out
}

fn stored(seq: u64, rows: &[ghostty_vt::Row]) -> Stored {
    let l = line::encode(rows);
    Stored {
        seq,
        flags: l.flags,
        display_cols: l.display_cols,
        text: String::from_utf8_lossy(&l.text).into_owned(),
        style: l.style,
    }
}

#[cfg(test)]
mod tests;
