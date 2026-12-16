//! Rows as they go over the wire, and the text of a selection of them. No IO: the handlers in `history.rs` read the
//! lines and lay them out (`docs/dogr-backend/api.md` 4.2 and 4.3).

use super::history_types::{HistoryColor, HistoryRow, HistoryRun, HistoryStyle};
use crate::history::reflow::VisualRow;
use ghostty_vt::{Cell, Color, Style, Wide};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

/// What a row costs a viewer besides its runs, as `max_bytes` of a fetch counts it: its numbers and its list of runs.
const ROW_COST: usize = 64;
/// What a run costs a viewer besides its text: the run, and its entry in the table of styles.
const RUN_COST: usize = 48;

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
/// * `plain` - only the text: every cell counts as unstyled and unlinked, so a row is one run of style 0 (the default
///   style, the only entry of the table) and the links table is empty.
///
/// Returns the styles, the links and the rows.
// TEST: api/history_wire/tests.rs
pub fn encode(rows: &[VisualRow], plain: bool) -> (Vec<HistoryStyle>, Vec<String>, Vec<HistoryRow>) {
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
            let style = if plain { Style::default() } else { cell.style };
            let s = index_of(&mut style_ids, &mut styles, &style, style_of(&style));
            let link = cell.link.as_ref().filter(|_| !plain);
            let l = link.map(|uri| index_of(&mut link_ids, &mut links, uri, uri.clone()));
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

/// What each row would cost a viewer that keeps the page, as `max_bytes` of a fetch counts it: the row, each of its
/// runs, their text, and the text of a link each time a run uses it. An estimate that always gives the same number for
/// the same rows, close to what a Rust viewer holds for them, not a measure of any one program's memory.
///
/// * `rows` - the rows, as laid out for the viewer's width.
/// * `plain` - as for [`encode`]: the cost of the rows in the text-only form.
///
/// Returns one number for each row, in order.
// TEST: api/history_wire/tests.rs[a_rows_cost_counts_its_runs_its_text_and_its_links_and_a_plain_row_is_cheaper]
pub fn costs(rows: &[VisualRow], plain: bool) -> Vec<usize> {
    rows.iter()
        .map(|row| {
            // One row at a time: its own tables hold just what it uses.
            let (_, links, mut encoded) = encode(std::slice::from_ref(row), plain);
            let runs = encoded.pop().map_or_else(Vec::new, |r| r.runs);
            let link_text = |run: &HistoryRun| run.l.map_or(0, |l| links[l as usize].len());
            ROW_COST + runs.iter().map(|run| RUN_COST + run.text.len() + link_text(run)).sum::<usize>()
        })
        .collect()
}

/// Which rows of a page stay when it is over its budget: the ones nearest the place the viewer asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// The last rows: a page of the rows above an anchor (`before`, `tail`) keeps those next to the anchor.
    Newest,
    /// The first rows: a page of the rows below an anchor (`after`).
    Oldest,
    /// The rows around this one: a page centered on a row (`around`). It grows a row above and then a row below in
    /// turn; a side stops at the first row it cannot afford and the other goes on, so the two sides can differ.
    // TEST: api/history_wire/tests.rs[a_page_over_its_budget_keeps_the_rows_nearest_the_place_asked_for]
    Around(usize),
}

/// The rows of a page that fit a budget.
///
/// * `costs` - what each row of the page costs, from [`costs`].
/// * `keep` - which rows stay.
/// * `max` - the most the rows may cost together. One row always stays, however much it costs, so a page that was
///   asked for is never empty and a viewer that pages always moves on.
///
/// Returns the range of the rows that stay; empty only when there are no rows.
// TEST: api/history_wire/tests.rs[a_page_over_its_budget_keeps_the_rows_nearest_the_place_asked_for, an_around_page_grows_a_side_until_its_next_row_is_too_dear_and_the_other_side_goes_on]
pub fn fit(costs: &[usize], keep: Keep, max: usize) -> Range<usize> {
    let n = costs.len();
    if n == 0 {
        return 0..0;
    }
    // The first row taken is the one nearest the place; each next one is the next nearest, on the side `keep` names.
    let (mut start, mut end) = match keep {
        Keep::Newest => (n - 1, n),
        Keep::Oldest => (0, 1),
        Keep::Around(center) => (center.min(n - 1), center.min(n - 1) + 1),
    };
    let mut used = costs[start..end].iter().sum::<usize>();
    loop {
        let mut grew = false;
        // Around grows both ways, a row above and then a row below, so the row asked for stays near the middle while
        // both sides fit. Each side stops by itself at a row it cannot afford, so when one side is stuck the other side
        // takes the rest of the budget: the sides can differ (documented in api.md 4.3, so do not "fix" this to a
        // symmetric cut without changing the document and the schema text).
        if keep != Keep::Oldest && start > 0 && used + costs[start - 1] <= max {
            start -= 1;
            used += costs[start];
            grew = true;
        }
        if keep != Keep::Newest && end < n && used + costs[end] <= max {
            used += costs[end];
            end += 1;
            grew = true;
        }
        if !grew {
            return start..end;
        }
    }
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
