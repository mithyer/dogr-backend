//! `terminal.history.metrics`, `terminal.history.fetch` and `terminal.history.copy`: the row count, pages and
//! selections of a terminal's stored lines and its live screen, laid out for the viewer's width
//! (`docs/dogr-backend/api.md` 4.3).
//!
//! A call takes a snapshot under the core lock (which lines there are, and the live screen's lines as copies), then
//! lays rows out on a blocking thread without the lock, so a terminal's output never waits for a viewer.

use super::history_types::*;
use super::history_wire::{self, Edge, Selection};
use super::*;
use crate::history::live::live_lines;
use crate::history::metrics::{Answer, stored_height};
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
    /// the pager must never get fewer lines than it asked for.
    fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>> {
        let stored_to = to.min(self.live_start);
        let mut out = Vec::new();
        if from < stored_to {
            let want = (stored_to - from) as usize;
            out = self.history.read(from, want)?;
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

/// The lines of terminal `id` now.
///
/// * `core` - the core.
/// * `id` - the terminal.
/// * `keep` - leave a finished terminal's history open (a metrics call: its counts live in the open history).
///
/// Returns the lines and which there are, or `None` when the terminal has no history (it is off, or there was never
/// one).
fn try_snapshot(core: &Core, id: u32, keep: bool) -> Option<(Source, Bounds)> {
    let mut st = core.lock();
    let live = st.reg.terminals.get(&id).is_some_and(|t| t.is_live());
    let recording = st.taps.get(&id).map(|tap| tap.history().clone());
    let history = recording.or_else(|| core.history(&mut st, id, false))?;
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

/// The page asked for.
fn at(target: &HistoryTarget, cols: u16) -> Result<At, RpcError> {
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
        (Some(a), ..) => At::Before(a),
        (_, Some(a), _) => At::After(a),
        (.., Some(around)) => At::Around(around.anchor),
        _ => At::Tail { scroll_up: target.scroll_up.unwrap_or(0), scroll_cols: target.scroll_cols.unwrap_or(cols) },
    })
}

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
    if p.cols < 2 {
        return Err(RpcError::invalid_params(
            "cols is at least 2 for the metrics: at 1 a terminal cuts a character made of several code points apart",
        ));
    }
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
    let cols = p.cols;
    let counted = blocking(move || {
        let history = &source.history;
        let layout = match history.metrics().ask(history, cols, METRICS_WAIT) {
            Answer::Ready(layout) => layout,
            Answer::Building(done) => return Ok((None, Some(done), true)),
            Answer::Failed => return Err(unreadable(io::Error::other("counting its rows hit a disk error"))),
        };
        // The stored lines before the live screen, then the live screen's own rows: the same lines `fetch` pages over.
        let stored = layout.row_of(history, source.live_start).map_err(unreadable)?;
        let live: u64 = source.live.iter().map(|l| u64::from(stored_height(l, cols))).sum();
        Ok((Some(stored + live), None, history.healthy()))
    })
    .await?;
    let (total_visual_rows, progress, healthy) = counted;
    let state = match (total_visual_rows, healthy) {
        (None, _) => HistoryState::Building,
        (_, true) => HistoryState::Ok,
        (_, false) => HistoryState::Gap,
    };
    Ok(HistoryMetricsResult { total_visual_rows, base_seq, live_start_seq, alt_screen, state, progress })
}

pub(super) async fn terminal_history_fetch(
    core: Ctx<'_>,
    p: HistoryFetchParams,
) -> Result<HistoryFetchResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    width(p.cols)?;
    let at = at(&p.target, p.cols)?;
    let limit = p.limit.filter(|n| *n > 0).unwrap_or(u32::from(p.rows)).clamp(1, MAX_ROWS) as usize;
    let (source, bounds) = snapshot(core, id)?;
    let live_start_seq = source.live_start;
    let page = blocking(move || pager::page(&source, bounds, p.cols, limit, at).map_err(unreadable)).await?;
    let anchor = |r: &crate::history::reflow::VisualRow| Anchor { seq: r.seq, sub_wrap: r.sub_wrap };
    let (head_anchor, tail_anchor) = (page.rows.first().map(anchor), page.rows.last().map(anchor));
    let (styles, links, rows) = history_wire::encode(&page.rows);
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
        bytes += chunk.iter().map(|l| l.text.len()).sum::<usize>();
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
