//! Rows as they go over the wire, and the text of a selection of them. No IO: the handlers in `history.rs` read the
//! lines and lay them out (`docs/dogr-backend/api.md` 4.2 and 4.3).

use super::history_types::{HistoryColor, HistoryRow, HistoryRun, HistoryStyle};
use crate::history::reflow::VisualRow;
use ghostty_vt::{Cell, Color, Style, Wide};
use std::cmp::Ordering;
use std::collections::HashMap;

fn color(c: Color) -> Option<HistoryColor> {
    match c {
        Color::None => None,
        Color::Palette(i) => Some(HistoryColor::Ansi(i)),
        Color::Rgb(r, g, b) => Some(HistoryColor::Rgb([r, g, b])),
    }
}

/// The index of `key` in `table`, adding it when it is not there yet.
fn index_of<K: std::hash::Hash + Eq + Clone, V>(
    ids: &mut HashMap<K, u32>,
    table: &mut Vec<V>,
    key: &K,
    make: V,
) -> u32 {
    *ids.entry(key.clone()).or_insert_with(|| {
        table.push(make);
        (table.len() - 1) as u32
    })
}

/// Encode rows as runs of text over a table of styles and one of links, each entry once however often it is used.
///
/// * `rows` - the rows, as laid out for the viewer's width.
///
/// Returns the styles, the links and the rows.
// TEST: api/history_wire/tests.rs
pub fn encode(rows: &[VisualRow]) -> (Vec<HistoryStyle>, Vec<String>, Vec<HistoryRow>) {
    let (mut styles, mut style_ids) = (Vec::new(), HashMap::<Style, u32>::new());
    let (mut links, mut link_ids) = (Vec::new(), HashMap::<String, u32>::new());
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut runs: Vec<HistoryRun> = Vec::new();
        let mut columns = 0;
        for cell in &row.cells {
            // A spacer holds no text: the wide character before it, or the next row, already has its column.
            let width = match cell.wide {
                Wide::Narrow => 1,
                Wide::Wide => 2,
                Wide::SpacerTail | Wide::SpacerHead => continue,
            };
            columns += width;
            let s = index_of(&mut style_ids, &mut styles, &cell.style, style_of(&cell.style));
            let l = cell.link.as_ref().map(|uri| index_of(&mut link_ids, &mut links, uri, uri.clone()));
            // A cell that was never written is a blank.
            let text = if cell.text.is_empty() { " " } else { cell.text.as_str() };
            match runs.last_mut() {
                Some(run) if run.s == s && run.l == l => run.text.push_str(text),
                _ => runs.push(HistoryRun { text: text.to_string(), s, l }),
            }
        }
        out.push(HistoryRow {
            seq: row.seq,
            sub_wrap: row.sub_wrap,
            wrapped_next: row.wrapped_next,
            cells: columns,
            runs,
        });
    }
    (styles, links, out)
}

fn style_of(s: &Style) -> HistoryStyle {
    HistoryStyle {
        fg: color(s.fg).unwrap_or(HistoryColor::Default),
        bg: color(s.bg),
        flags: s.flags,
        uc: color(s.underline_color),
    }
}

/// One end of a selection: a row of a line, and a column in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Edge {
    pub seq: u64,
    pub sub_wrap: u32,
    pub col: u32,
}

/// Where a row is against an edge, when the edge's `sub_wrap` past the line's last row means that row.
fn place(row: &VisualRow, edge: &Edge) -> Ordering {
    match row.seq.cmp(&edge.seq) {
        Ordering::Equal if row.sub_wrap == edge.sub_wrap || (!row.wrapped_next && row.sub_wrap < edge.sub_wrap) => {
            Ordering::Equal
        }
        Ordering::Equal => row.sub_wrap.cmp(&edge.sub_wrap),
        other => other,
    }
}

/// The text between two edges, collected from the rows of whole lines, a few lines at a time.
pub struct Selection {
    from: Edge,
    to: Edge,
    text: String,
    /// A row was taken: the next line starts after a line break.
    started: bool,
}

impl Selection {
    /// A selection between two edges, in either order.
    pub fn new(a: Edge, b: Edge) -> Selection {
        Selection { from: a.min(b), to: a.max(b), text: String::new(), started: false }
    }

    /// Take the part of `rows` that is selected. Rows come in order, and each batch ends where a line ends.
    pub fn add(&mut self, rows: &[VisualRow]) {
        for row in rows {
            let (at_from, at_to) = (place(row, &self.from), place(row, &self.to));
            if at_from == Ordering::Less || at_to == Ordering::Greater {
                continue;
            }
            // The rows of one line join; a line after another starts on a new line.
            if row.sub_wrap == 0 && self.started {
                self.text.push('\n');
            }
            self.started = true;
            let first = if at_from == Ordering::Equal { self.from.col } else { 0 };
            let last = if at_to == Ordering::Equal { self.to.col } else { u32::MAX };
            take(&mut self.text, &row.cells, first, last);
        }
    }

    /// The text so far.
    pub fn text(self) -> String {
        self.text
    }
}

/// Add the text of the cells that touch columns `first..=last`: a wide character counts for both of its columns,
/// and a selection that starts on the second one still takes the character.
fn take(text: &mut String, cells: &[Cell], first: u32, last: u32) {
    for (col, cell) in (0u32..).zip(cells) {
        let end = if cell.wide == Wide::Wide { col + 1 } else { col };
        if matches!(cell.wide, Wide::SpacerTail | Wide::SpacerHead) || col > last || end < first {
            continue;
        }
        text.push_str(if cell.text.is_empty() { " " } else { &cell.text });
    }
}

#[cfg(test)]
mod tests;
