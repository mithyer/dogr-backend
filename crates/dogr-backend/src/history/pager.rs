//! Which rows of a terminal's lines a viewer gets for `terminal.history.fetch`.
//!
//! Lines are the stable thing and rows are not: a row exists only at one width, so a position is an anchor (a line
//! and a row inside it) and every call lays out just the lines near it. A call reads at most about `2 * limit + 1`
//! lines, since every line is at least one row. The design is in `docs/dogr-backend/api.md` 4.1 and 4.3.

use super::Stored;
use super::reflow::{VisualRow, reflow};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::io;

/// How many lines the walk of a `tail` scrolled up reads and lays out at a time.
const WALK_LINES: u64 = 256;

/// A row's place: its line, and which row of the line it is at the viewer's width. Also the anchor of the API.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Anchor {
    /// The line: a number that is never used again while the terminal lives.
    pub seq: u64,
    /// Which row of the line, from 0, at the width asked for. Past the line's last row it means the last row.
    #[serde(default)]
    pub sub_wrap: u32,
}

/// The lines there are: `[base, end)`. Below `base` is gone (evicted or cleared), `end` is the next line to come.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub base: u64,
    pub end: u64,
}

/// Where a page is.
#[derive(Clone, Copy, Debug)]
pub enum At {
    /// The rows right above the anchor.
    Before(Anchor),
    /// The rows right below the anchor.
    After(Anchor),
    /// The rows around the anchor, the anchor's row among them.
    Around(Anchor),
    /// The newest rows, or those that end `scroll_up` rows above the newest, counted at `scroll_cols`.
    Tail { scroll_up: u64, scroll_cols: u16 },
}

/// A page of rows and what is left on either side of it.
#[derive(Debug)]
pub struct Page {
    pub rows: Vec<VisualRow>,
    pub more_before: bool,
    pub more_after: bool,
    /// The anchor asked for was below `base`: the page is what is left, from the oldest row.
    pub clamped: bool,
}

/// Where the lines come from. The caller owns the locking and the disk, so the choosing of rows is plain code.
pub trait Lines {
    /// Lines `from..to`, which are within the bounds.
    fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>>;
}

/// The rows of lines `from..to`, laid out.
struct Window {
    rows: Vec<VisualRow>,
    /// The first line is the oldest there is.
    at_base: bool,
    /// The last line is the newest there is.
    at_end: bool,
}

impl Window {
    /// Read and lay out lines `from..to` (cut to the bounds).
    fn new(lines: &dyn Lines, b: Bounds, cols: u16, from: u64, to: u64) -> io::Result<Window> {
        let (from, to) = (from.max(b.base), to.min(b.end));
        let rows = if from < to { reflow(&lines.read(from, to)?, cols) } else { Vec::new() };
        Ok(Window { rows, at_base: from <= b.base, at_end: to >= b.end })
    }

    /// The index of the row `a` names; a `sub_wrap` past the line's last row is its last row.
    fn index(&self, a: Anchor) -> usize {
        let first = self.rows.iter().position(|r| r.seq == a.seq).expect("the window holds the anchor's line");
        let height = self.rows[first..].iter().take_while(|r| r.seq == a.seq).count();
        first + (a.sub_wrap as usize).min(height - 1)
    }

    /// The page of rows `start..end` of the window.
    fn page(mut self, start: usize, end: usize, clamped: bool) -> Page {
        let end = end.min(self.rows.len());
        let (more_before, more_after) = (start > 0 || !self.at_base, end < self.rows.len() || !self.at_end);
        self.rows.truncate(end);
        let rows = self.rows.split_off(start.min(end));
        Page { rows, more_before, more_after, clamped }
    }
}

/// Choose a page.
///
/// * `lines` - where the lines are read from.
/// * `bounds` - which lines there are.
/// * `cols` - the viewer's width.
/// * `limit` - the most rows in the page (at least 1).
/// * `at` - where the page is.
///
/// Returns the rows, oldest first, each once. An anchor below the bounds is moved to the oldest row and the page says
/// so; one past the end has nothing after it; a `sub_wrap` past the end of its line is that line's last row.
// TEST: history/pager/tests.rs
pub fn page(lines: &dyn Lines, bounds: Bounds, cols: u16, limit: usize, at: At) -> io::Result<Page> {
    let (base, end, limit64) = (bounds.base, bounds.end, limit as u64);
    let below = |a: Anchor| a.seq < base;
    if end <= base {
        let clamped = matches!(at, At::Before(a) | At::After(a) | At::Around(a) if below(a));
        return Ok(Page { rows: Vec::new(), more_before: false, more_after: false, clamped });
    }
    let window = |from: u64, to: u64| Window::new(lines, bounds, cols, from, to);
    match at {
        At::Before(a) if below(a) => Ok(Page { rows: Vec::new(), more_before: false, more_after: true, clamped: true }),
        At::Before(a) => {
            // Rows before a row of line `a.seq`, or all the rows when the anchor is past the end.
            let line = a.seq.min(end);
            let w = window(line.saturating_sub(limit64), line + 1)?;
            let p = if line < end { w.index(a) } else { w.rows.len() };
            let mut page = w.page(p.saturating_sub(limit), p, false);
            page.more_after = line < end;
            Ok(page)
        }
        At::After(a) => {
            // A lost anchor leaves the oldest row as the first one after it.
            let (seq, clamped) = if below(a) { (base, true) } else { (a.seq, false) };
            if seq >= end {
                return Ok(Page { rows: Vec::new(), more_before: true, more_after: false, clamped });
            }
            let w = window(seq, seq + limit64 + 1)?;
            let start = if clamped { 0 } else { w.index(a) + 1 };
            Ok(w.page(start, start + limit, clamped))
        }
        At::Around(a) => {
            let (anchor, clamped) = match a.seq {
                s if s < base => (Anchor { seq: base, sub_wrap: 0 }, true),
                s if s >= end => (Anchor { seq: end - 1, sub_wrap: u32::MAX }, false),
                _ => (a, false),
            };
            let w = window(anchor.seq.saturating_sub(limit64), anchor.seq + limit64 + 1)?;
            // Half the page above the row, and when the end is near the page is moved up to stay full.
            let start = w.index(anchor).saturating_sub(limit / 2).min(w.rows.len().saturating_sub(limit));
            Ok(w.page(start, start + limit, clamped))
        }
        At::Tail { scroll_up, scroll_cols } => {
            let a = if scroll_up == 0 {
                Anchor { seq: end - 1, sub_wrap: u32::MAX }
            } else {
                let there = walk_up(lines, bounds, scroll_cols.max(1), scroll_up)?;
                // The same place in the line at the viewer's width.
                let sub = u64::from(there.sub_wrap) * u64::from(scroll_cols.max(1)) / u64::from(cols);
                Anchor { seq: there.seq, sub_wrap: sub.try_into().unwrap_or(u32::MAX) }
            };
            let w = window(a.seq.saturating_sub(limit64), a.seq + 1)?;
            let p = w.index(a);
            Ok(w.page((p + 1).saturating_sub(limit), p + 1, false))
        }
    }
}

/// The row that is `up` rows above the newest, at width `cols`: the oldest row when there are fewer.
fn walk_up(lines: &dyn Lines, b: Bounds, cols: u16, mut up: u64) -> io::Result<Anchor> {
    let mut hi = b.end;
    while hi > b.base {
        let lo = hi.saturating_sub(WALK_LINES).max(b.base);
        let rows = reflow(&lines.read(lo, hi)?, cols);
        // Line by line from the newest: a line is `height` rows, and the row sought is in the first one that is more
        // than what is left to climb.
        let mut i = rows.len();
        while i > 0 {
            let seq = rows[i - 1].seq;
            let first = rows[..i].iter().rposition(|r| r.seq != seq).map_or(0, |at| at + 1);
            let height = (i - first) as u64;
            if up < height {
                return Ok(Anchor { seq, sub_wrap: (height - 1 - up) as u32 });
            }
            up -= height;
            i = first;
        }
        hi = lo;
    }
    Ok(Anchor { seq: b.base, sub_wrap: 0 })
}

#[cfg(test)]
mod tests;
