//! `terminal.history.search`: the matches of a text in a terminal's lines, a window of lines at a time
//! (`docs/dogr-backend/api.md` 7).
//!
//! A call takes a snapshot under the core lock, then scans on a blocking thread without it, and stops between two
//! reads when its request is cancelled, so typing another letter in a Find panel ends the scan of the one before.

use super::*;
use crate::history::search::{Hit, Request, SCAN_BUDGET, search};

/// The most matches a call returns, and how many it returns when it is not told.
const MAX_LIMIT: u32 = 1000;
const DEFAULT_LIMIT: u32 = 200;
/// The longest text a call looks for, in bytes.
const MAX_QUERY: usize = 1024;

// TEST: tests/history_search.rs
pub(in crate::api) async fn terminal_history_search(
    core: Ctx<'_>,
    p: HistorySearchParams,
) -> Result<HistorySearchResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    if p.query.is_empty() || p.query.len() > MAX_QUERY {
        return Err(RpcError::invalid_params(format!("query is 1 to {MAX_QUERY} bytes")));
    }
    if p.scan_lines == Some(0) {
        return Err(RpcError::invalid_params("scan_lines is at least 1"));
    }
    if p.cols.is_some_and(|cols| cols < 2) {
        return Err(RpcError::invalid_params(NARROW));
    }
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize;
    let (source, bounds) = snapshot(core, id)?;
    // Asked on this task: a blocking thread has no request to look at.
    let cancelled = crate::server::cancel_probe();
    let found = blocking(move || {
        let req = Request {
            needle: &p.query,
            limit,
            cols: p.cols,
            before: p.before,
            scan_lines: p.scan_lines,
            budget: SCAN_BUDGET,
        };
        let mut found = search(&source, bounds, &req, &cancelled).map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted => crate::server::cancelled(),
            _ => unreadable(e),
        })?;
        if let Some(cols) = p.cols {
            number_rows(&source, cols, &mut found.hits).map_err(unreadable)?;
        }
        Ok(found)
    })
    .await?;
    Ok(HistorySearchResult {
        items: found.hits,
        found: (limit == 0).then_some(found.found),
        next_before: found.next_before,
        scanned_lines: found.scanned_lines,
        done: found.done,
    })
}

/// Give matches their rows in the scrollbar's numbering, when their width is counted already.
///
/// * `source` - the lines the matches are in.
/// * `cols` - the width the matches were placed at.
/// * `hits` - the matches; one without a wrapped row (`sub_wrap`) gets no scrollbar row either.
///
/// A width that is not counted is left alone: a search must not start a count, or wait for one, that the viewer did
/// not ask for (the same rule as a `fetch` that is not around a scrollbar row).
fn number_rows(source: &Source, cols: u16, hits: &mut [Hit]) -> io::Result<()> {
    let Some(layout) = source.history.metrics().peek(&source.history, cols) else { return Ok(()) };
    let seqs: Vec<u64> = hits.iter().map(|h| h.seq).collect();
    let rows = source.rows_before_each(&layout, cols, &seqs)?;
    for (hit, row) in hits.iter_mut().zip(rows) {
        hit.visual_row = hit.sub_wrap.map(|sub_wrap| row + u64::from(sub_wrap));
    }
    Ok(())
}
