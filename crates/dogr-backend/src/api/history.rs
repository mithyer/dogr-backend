//! `terminal.history.metrics`, `terminal.history.fetch` and `terminal.history.copy`: the row count, pages and
//! selections of a terminal's stored lines and its live screen, laid out for the viewer's width
//! (`docs/dogr-backend/api.md` 4.3).
//!
//! A call takes a snapshot under the core lock (which lines there are, and the live screen's lines as copies), then
//! lays rows out on a blocking thread without the lock, so a terminal's output never waits for a viewer.

use super::history_types::*;
use super::history_wire::{self, Edge, Keep, Selection};
use super::*;
use crate::history::live::live_lines;
use crate::history::metrics::{Answer, Layout, scan, stored_height};
use crate::history::pager::{self, Anchor, At, Bounds, Lines};
use crate::history::reflow::reflow;
use crate::history::{History, Stored};

/// The most rows one fetch returns.
const MAX_ROWS: u32 = 512;
/// How many lines a copy lays out at a time, so a long selection never holds all its rows at once.
const COPY_CHUNK: u64 = 256;
/// The most text a copy reads.
const COPY_MAX_BYTES: usize = 8 << 20;
/// How long a metrics call waits for a count that is still running before it answers `building`.
const METRICS_WAIT: Duration = Duration::from_millis(200);

/// The lines of a terminal as of one moment: the stored ones, then the ones still on its screen.
struct Source {
    history: Arc<History>,
    /// The seq of the first line that is not stored yet: the lines before it are in `history`.
    live_start: u64,
    /// The lines of the live screen, from `live_start` on, as they were at that moment.
    live: Vec<Stored>,
    /// A full-screen program has the alternate screen up, as of that moment.
    alt_screen: bool,
}

impl Lines for Source {
    /// Lines `from..to` of the bounds. A history that moved on (eviction, a cut) since the snapshot is an error:
    /// the pager must never get fewer lines than it asked for. When it is the oldest lines that went (eviction), the
    /// error is `NotFound`, so a scan from the newest end can keep what it found.
    // TEST: history/search/tests.rs[eviction_mid_scan_returns_found_hits_instead_of_failing]
    fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>> {
        let stored_to = to.min(self.live_start);
        let mut out = Vec::new();
        if from < stored_to {
            let want = (stored_to - from) as usize;
            out = self.history.read(from, want)?;
            if out.first().is_none_or(|l| l.seq > from) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "the oldest lines were evicted while they were read",
                ));
            }
            if out.len() != want || out[0].seq != from {
                return Err(io::Error::other("the history changed while it was read"));
            }
        }
        if to > self.live_start {
            let (a, b) = (from.max(self.live_start) - self.live_start, to - self.live_start);
            out.extend_from_slice(&self.live[a as usize..b as usize]);
        }
        Ok(out)
    }
}

impl Source {
    /// The rows of the lines before `seq` at the width `layout` was made for: the counted stored lines, then the
    /// live screen's own.
    ///
    /// * `layout` - the counts of the stored lines.
    /// * `cols` - the width of `layout`.
    /// * `seq` - a line, or the end of the lines for all of them.
    fn rows_before(&self, layout: &Layout, cols: u16, seq: u64) -> io::Result<u64> {
        Ok(self.rows_before_each(layout, cols, &[seq])?[0])
    }

    /// [`Source::rows_before`] for several lines, reading each stretch of stored lines once.
    ///
    /// * `layout` - the counts of the stored lines.
    /// * `cols` - the width of `layout`.
    /// * `seqs` - lines, or the end of the lines, in any order.
    ///
    /// Returns the rows before each, in the order of `seqs`.
    // TEST: tests/history_search.rs[matches_say_their_row_in_the_scrollbar_and_the_wrapped_row_they_start_in]
    fn rows_before_each(&self, layout: &Layout, cols: u16, seqs: &[u64]) -> io::Result<Vec<u64>> {
        let stored: Vec<u64> = seqs.iter().map(|&seq| seq.min(self.live_start)).collect();
        let mut rows = layout.rows_of(&self.history, &stored)?;
        // The live lines above a line add their rows: running totals, as far as the farthest line needs.
        let most = seqs.iter().map(|&seq| seq.saturating_sub(self.live_start) as usize).max().unwrap_or(0);
        let mut above = vec![0u64];
        for l in self.live.iter().take(most) {
            above.push(above[above.len() - 1] + u64::from(stored_height(l, cols)));
        }
        for (row, &seq) in rows.iter_mut().zip(seqs) {
            *row += above[seq.saturating_sub(self.live_start) as usize];
        }
        Ok(rows)
    }

    /// The line and the row of it that sit at a scrollbar row.
    ///
    /// * `layout` - the counts of the stored lines.
    /// * `cols` - the width of `layout`.
    /// * `row` - counted from 0 at the oldest row.
    ///
    /// Returns `(seq, sub_wrap)`, or `None` when the row is past the last one.
    fn locate(&self, layout: &Layout, cols: u16, row: u64) -> io::Result<Option<(u64, u32)>> {
        let stored = layout.row_of(&self.history, self.live_start)?;
        if row < stored {
            return layout.locate(&self.history, row);
        }
        let heights: Vec<u32> = self.live.iter().map(|l| stored_height(l, cols)).collect();
        Ok(scan(&heights, self.live_start, row - stored))
    }
}

/// The lines of terminal `id` now.
///
/// * `core` - the core.
/// * `id` - the terminal.
/// * `keep` - leave a finished terminal's history open (a metrics call: its counts live in the open history).
///
/// Returns the lines and which there are, or `None` when the terminal has no history (it is off, or there was never
/// one).
// TEST: api/history/tests.rs[a_finished_terminals_history_stays_open_after_a_count_and_while_its_counts_are_asked]
fn try_snapshot(core: &Core, id: u32, keep: bool) -> Option<(Source, Bounds)> {
    let mut st = core.lock();
    let live = st.reg.terminals.get(&id).is_some_and(|t| t.is_live());
    let recording = st.taps.get(&id).map(|tap| tap.history().clone());
    let history = recording.or_else(|| core.history(&mut st, id, false))?;
    if !live {
        // Nothing writes to a finished terminal's history, so what this read sees is what the history events compare
        // with: opening it here must not tell its subscribers that it moved (Audit #25).
        st.events.note_history(id, (history.visible_from(), history.next_seq()));
    }
    // Nothing writes to a finished terminal's history, so it is not kept open for the next call, unless a viewer is
    // using its counts: they are lost with it, and one that was still building would start over on every call.
    if !live && !keep && !history.metrics().in_use() {
        st.histories.remove(&id);
    }
    let alt_screen = st.screens.get(&id).is_some_and(|s| s.alt_screen());
    // Both numbers are read under the lock the terminal's output is fed under: no line is stored in between.
    let live_start = history.next_seq();
    let live = match (st.taps.get(&id), st.screens.get(&id)) {
        // On the alternate screen nothing is stored, and the primary screen under it is not what the viewer sees.
        (Some(tap), Some(screen)) if !screen.alt_screen() => {
            // From the mark on: the rows above one inside the active screen are the old screen of a restored
            // terminal, display only and not part of the view (`storage.md` 3.1). A lost mark leaves the active screen.
            let from = tap.live_row(screen).unwrap_or_else(|| screen.scrollback_rows());
            live_lines(screen, from, live_start)
        }
        _ => Vec::new(),
    };
    let bounds = Bounds { base: history.visible_from(), end: live_start + live.len() as u64 };
    Some((Source { history, live_start, live, alt_screen }, bounds))
}

/// `try_snapshot` for a call that cannot go on without a history: `unavailable` when there is none.
fn snapshot(core: &Core, id: u32) -> Result<(Source, Bounds), RpcError> {
    try_snapshot(core, id, false).ok_or_else(|| {
        let name = crate::terminals::address(id);
        RpcError::new("unavailable", format!("{name} has no stored history"), "history_disk_mb = 0 turns it off")
    })
}

fn unreadable(e: io::Error) -> RpcError {
    RpcError::new("unavailable", format!("the history could not be read: {e}"), "try again")
}

/// Run `work` on a blocking thread and return what it returns.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(e) => Err(RpcError::new("internal", format!("the history reader stopped: {e}"), "try again")),
    }
}

/// Where the page is: a place the pager understands, or a scrollbar row that needs the counts to become one.
enum Place {
    At(At),
    Row(u64),
}

/// The page asked for.
fn at(target: &HistoryTarget, cols: u16) -> Result<Place, RpcError> {
    let tail = target.tail == Some(true);
    let named = [target.before.is_some(), target.after.is_some(), target.around.is_some(), tail];
    if named.iter().filter(|set| **set).count() != 1 {
        return Err(RpcError::invalid_params("target needs exactly one of before, after, around and tail"));
    }
    if !tail && (target.scroll_up.is_some() || target.scroll_cols.is_some()) {
        return Err(RpcError::invalid_params("scroll_up and scroll_cols go with tail"));
    }
    if target.scroll_cols == Some(0) {
        return Err(RpcError::invalid_params("scroll_cols is at least 1"));
    }
    Ok(match (target.before, target.after, &target.around) {
        (Some(a), ..) => Place::At(At::Before(a)),
        (_, Some(a), _) => Place::At(At::After(a)),
        (.., Some(around)) => match (around.anchor, around.visual_row) {
            (Some(anchor), None) => Place::At(At::Around(anchor)),
            (None, Some(row)) => Place::Row(row),
            _ => return Err(RpcError::invalid_params("around needs exactly one of anchor and visual_row")),
        },
        _ => Place::At(At::Tail {
            scroll_up: target.scroll_up.unwrap_or(0),
            scroll_cols: target.scroll_cols.unwrap_or(cols),
        }),
    })
}

/// The width of a request, which every call that lays rows out takes: 0 is `invalid_params`.
///
/// * `cols` - the viewer's width in columns.
fn width(cols: u16) -> Result<(), RpcError> {
    match cols {
        0 => Err(RpcError::invalid_params("cols is at least 1")),
        _ => Ok(()),
    }
}

/// The rows of a terminal at a width: the counted stored lines plus the live screen's rows, or how far the count is.
// TEST: tests/history_metrics.rs
pub(super) async fn terminal_history_metrics(
    core: Ctx<'_>,
    p: HistoryMetricsParams,
) -> Result<HistoryMetricsResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    width(p.cols)?;
    let Some((source, bounds)) = try_snapshot(core, id, true) else {
        let alt_screen = core.lock().screens.get(&id).is_some_and(|s| s.alt_screen());
        return Ok(HistoryMetricsResult {
            total_visual_rows: None,
            base_seq: 0,
            live_start_seq: 0,
            alt_screen,
            state: HistoryState::Disabled,
            progress: None,
        });
    };
    let (base_seq, live_start_seq, alt_screen) = (bounds.base, source.live_start, source.alt_screen);
    let (cols, end) = (p.cols, bounds.end);
    let counted = blocking(move || count(&source, end, cols, METRICS_WAIT)).await?;
    Ok(HistoryMetricsResult {
        total_visual_rows: counted.total,
        base_seq,
        live_start_seq,
        alt_screen,
        state: counted.state(),
        progress: counted.progress,
    })
}

/// What a count of a terminal's rows found.
struct Counted {
    /// The rows of all the lines, or `None` while the count is still running.
    total: Option<u64>,
    /// How far a running count is, 0 to 1.
    progress: Option<f32>,
    /// Every line the terminal printed is in the history; a disk failure leaves a gap.
    healthy: bool,
}

impl Counted {
    /// The state the call reports: still counting, counted, or counted with a gap in the history.
    // TEST: api/history/tests.rs[a_count_that_is_not_done_in_time_says_building_with_its_progress, a_counted_history_with_a_gap_says_gap_and_a_running_count_says_building_whatever_the_disk]
    fn state(&self) -> HistoryState {
        match (self.total, self.healthy) {
            (None, _) => HistoryState::Building,
            (_, true) => HistoryState::Ok,
            (_, false) => HistoryState::Gap,
        }
    }
}

/// Count the rows of all the lines at a width, waiting a little for a count that is running. Blocks, so call it off
/// the async runtime.
///
/// * `source` - the lines.
/// * `end` - the line the count stops before: the end of the lines for all of them.
/// * `cols` - the width in columns.
/// * `wait` - how long to wait before answering that the count is still running.
// TEST: api/history/tests.rs[a_count_that_is_not_done_in_time_says_building_with_its_progress]
fn count(source: &Source, end: u64, cols: u16, wait: Duration) -> Result<Counted, RpcError> {
    let history = &source.history;
    let layout = match history.metrics().ask(history, cols, wait) {
        Answer::Ready(layout) => layout,
        Answer::Building(done) => return Ok(Counted { total: None, progress: Some(done), healthy: true }),
        Answer::Failed => return Err(unreadable(io::Error::other("counting its rows hit a disk error"))),
    };
    // The stored lines, then the live screen's own rows: the same lines `fetch` pages over.
    let total = source.rows_before(&layout, cols, end).map_err(unreadable)?;
    Ok(Counted { total: Some(total), progress: None, healthy: history.healthy() })
}

/// What a page may cost: the `max_bytes` of a fetch, and whether its rows are counted as text only.
#[derive(Clone, Copy)]
struct Budget {
    /// The most the rows of the page may cost together (`history_wire::costs`).
    max: usize,
    /// The page is sent as text only (`plain`), so its rows cost what they cost in that form.
    plain: bool,
}

/// The index of the row an `around` page is centered on: the last row at or above the anchor, so a `sub_wrap` past the
/// end of its line is that line's last row, and an anchor below the page (an evicted line) is its first row.
///
/// * `rows` - the page's rows, in order.
/// * `anchor` - the place the page was made around.
// TEST: api/history/tests.rs[a_page_over_its_budget_is_cut_away_from_the_row_asked_for_and_says_so]
fn center(rows: &[crate::history::reflow::VisualRow], anchor: Anchor) -> usize {
    rows.iter().rposition(|r| (r.seq, r.sub_wrap) <= (anchor.seq, anchor.sub_wrap)).unwrap_or(0)
}

/// The page asked for, and the scrollbar numbers of its first row and of the whole terminal when the width is counted.
///
/// * `source` - the lines.
/// * `bounds` - which lines there are.
/// * `cols` - the viewer's width.
/// * `limit` - the most rows in the page.
/// * `place` - where the page is. A scrollbar row waits a little for the counts; any other place only uses counts
///   that exist already, because a page must not start a count the viewer did not ask for.
/// * `budget` - what the page may cost; rows over it are cut away at the end away from `place`, before the scrollbar
///   numbers are taken, so they describe the page that is sent.
// TEST: api/history/tests.rs[a_page_over_its_budget_is_cut_away_from_the_row_asked_for_and_says_so]
fn fetch_page(
    source: &Source,
    bounds: Bounds,
    cols: u16,
    limit: usize,
    place: Place,
    budget: Option<Budget>,
) -> Result<(pager::Page, Option<(u64, u64)>), RpcError> {
    let metrics = source.history.metrics();
    let (at, layout) = match place {
        // A cut since the snapshot moves the layout's base past the bounds': its rows count from another line than the
        // page does, so those numbers would contradict the page. Say nothing instead.
        Place::At(at) => (at, metrics.peek(&source.history, cols).filter(|l| l.base() == bounds.base)),
        Place::Row(row) => {
            let layout = match metrics.ask(&source.history, cols, METRICS_WAIT) {
                Answer::Ready(layout) => layout,
                Answer::Building(_) => {
                    return Err(RpcError::new(
                        "unavailable",
                        "the rows at this width are still being counted",
                        "ask terminal.history.metrics until it says ok, then fetch around the row",
                    ));
                }
                Answer::Failed => return Err(unreadable(io::Error::other("counting its rows hit a disk error"))),
            };
            if layout.base() != bounds.base {
                return Err(unreadable(io::Error::other("the history changed while it was read")));
            }
            // A row past the last one is an anchor past the end: the newest row.
            let found = source.locate(&layout, cols, row).map_err(unreadable)?;
            let anchor =
                found.map_or(Anchor { seq: bounds.end, sub_wrap: 0 }, |(seq, sub_wrap)| Anchor { seq, sub_wrap });
            (At::Around(anchor), Some(layout))
        }
    };
    let mut page = pager::page(source, bounds, cols, limit, at).map_err(unreadable)?;
    if let Some(budget) = budget {
        let keep = match at {
            // The rows next to the anchor stay: above it for `before` and `tail`, below it for `after`.
            At::Before(_) | At::Tail { .. } => Keep::Newest,
            At::After(_) => Keep::Oldest,
            At::Around(anchor) => Keep::Around(center(&page.rows, anchor)),
        };
        let kept = history_wire::fit(&history_wire::costs(&page.rows, budget.plain), keep, budget.max);
        // A row cut away is a row more of the terminal on that side, which the viewer fetches next from the anchor.
        page.more_before |= kept.start > 0;
        page.more_after |= kept.end < page.rows.len();
        page.rows.truncate(kept.end);
        page.rows.drain(..kept.start);
    }
    let numbers = match (&layout, page.rows.first()) {
        (Some(layout), Some(first)) => {
            let first_row =
                source.rows_before(layout, cols, first.seq).map_err(unreadable)? + u64::from(first.sub_wrap);
            Some((first_row, source.rows_before(layout, cols, bounds.end).map_err(unreadable)?))
        }
        _ => None,
    };
    Ok((page, numbers))
}

pub(super) async fn terminal_history_fetch(
    core: Ctx<'_>,
    p: HistoryFetchParams,
) -> Result<HistoryFetchResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    width(p.cols)?;
    let place = at(&p.target, p.cols)?;
    let limit = p.limit.filter(|n| *n > 0).unwrap_or(u32::from(p.rows)).clamp(1, MAX_ROWS) as usize;
    if p.max_bytes == Some(0) {
        return Err(RpcError::invalid_params("max_bytes is at least 1"));
    }
    let plain = p.plain == Some(true);
    let budget = p.max_bytes.map(|max| Budget { max: max as usize, plain });
    let (source, bounds) = snapshot(core, id)?;
    let live_start_seq = source.live_start;
    let (page, numbers) = blocking(move || fetch_page(&source, bounds, p.cols, limit, place, budget)).await?;
    let anchor = |r: &crate::history::reflow::VisualRow| Anchor { seq: r.seq, sub_wrap: r.sub_wrap };
    let (head_anchor, tail_anchor) = (page.rows.first().map(anchor), page.rows.last().map(anchor));
    let (styles, links, rows) = history_wire::encode(&page.rows, plain);
    Ok(HistoryFetchResult {
        styles,
        links,
        rows,
        head_anchor,
        tail_anchor,
        has_more_before: page.more_before,
        has_more_after: page.more_after,
        live_start_seq,
        clamped: page.clamped,
        first_visual_row: numbers.map(|n| n.0),
        total_visual_rows: numbers.map(|n| n.1),
    })
}

/// The text between two edges, a chunk of lines at a time.
///
/// * `lines` - the lines.
/// * `bounds` - which lines there are; an edge outside them is cut to the oldest or the newest row.
/// * `cols` - the width the selection was made at.
fn copy(lines: &dyn Lines, bounds: Bounds, cols: u16, a: Edge, b: Edge) -> Result<String, RpcError> {
    let mut selection = Selection::new(a, b);
    let (from, to) = (a.min(b).seq.max(bounds.base), a.max(b).seq.min(bounds.end.saturating_sub(1)));
    let (mut at, mut bytes) = (from, 0);
    while at <= to && bounds.base < bounds.end {
        let upto = (at + COPY_CHUNK).min(to + 1);
        let chunk = lines.read(at, upto).map_err(unreadable)?;
        // Each line adds the break after it, so a selection of empty lines is counted by the text it produces too.
        bytes += chunk.iter().map(|l| l.text.len() + 1).sum::<usize>();
        if bytes > COPY_MAX_BYTES {
            return Err(RpcError::invalid_params(format!("the selection is over {} MB of text", COPY_MAX_BYTES >> 20)));
        }
        selection.add(&reflow(&chunk, cols));
        at = upto;
    }
    Ok(selection.text())
}

pub(super) async fn terminal_history_copy(core: Ctx<'_>, p: HistoryCopyParams) -> Result<HistoryCopyResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    width(p.cols)?;
    let edge = |anchor: Anchor, col: u16| Edge { seq: anchor.seq, sub_wrap: anchor.sub_wrap, col: u32::from(col) };
    let (a, b) = (edge(p.start_anchor, p.start_col), edge(p.end_anchor, p.end_col));
    let (source, bounds) = snapshot(core, id)?;
    let text = blocking(move || copy(&source, bounds, p.cols, a, b)).await?;
    Ok(HistoryCopyResult { text })
}

mod search;
pub(super) use search::terminal_history_search;

#[cfg(test)]
mod tests;
