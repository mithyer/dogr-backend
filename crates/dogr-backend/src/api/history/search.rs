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
    if p.cols == Some(0) {
        return Err(RpcError::invalid_params("cols is at least 1"));
    }
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize;
    let (source, bounds) = snapshot(core, id)?;
    // Asked on this task: a blocking thread has no request to look at.
    let cancelled = crate::server::cancel_probe();
    let found = blocking(move || {
        let req = Request {
            needle: &p.query,
            regex: p.regex.unwrap_or(false),
            limit,
            cols: p.cols,
            before: p.before,
            scan_lines: p.scan_lines,
            budget: SCAN_BUDGET,
        };
        let mut found = search(&source, bounds, &req, &cancelled).map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted => crate::server::cancelled(),
            // The only input the search itself refuses is an expression that does not compile.
            io::ErrorKind::InvalidInput => RpcError::invalid_params(e.to_string()),
            _ => unreadable(e),
        })?;
        if let Some(cols) = p.cols {
            number_rows(&source, bounds.base, cols, &mut found.hits);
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
/// * `base` - the first line of the snapshot the search ran on; a count made from another line is not used.
/// * `cols` - the width the matches were placed at.
/// * `hits` - the matches; one without a wrapped row (`sub_wrap`) gets no scrollbar row either.
///
/// A width that is not counted is left alone: a search must not start a count, or wait for one, that the viewer did
/// not ask for (the same rule as a `fetch` that is not around a scrollbar row). The rows are an extra (`visual_row`
/// is optional), so lines that went missing since the count (evicted, or cut) leave the matches without them
/// instead of failing a search that found its matches.
// TEST: api/history/tests.rs[evicted_old_segment_does_not_fail_visual_row_for_live_search_hit]
pub(super) fn number_rows(source: &Source, base: u64, cols: u16, hits: &mut [Hit]) {
    let Some(layout) = source.history.metrics().peek(&source.history, cols).filter(|l| l.base() == base) else {
        return;
    };
    let seqs: Vec<u64> = hits.iter().map(|h| h.seq).collect();
    let Ok(rows) = source.rows_before_each(&layout, cols, &seqs) else { return };
    for (hit, row) in hits.iter_mut().zip(rows) {
        hit.visual_row = hit.sub_wrap.map(|sub_wrap| row + u64::from(sub_wrap));
    }
}
