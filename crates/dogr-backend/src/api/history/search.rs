//! `terminal.history.search`: the matches of a text in a terminal's lines, a window of lines at a time
//! (`docs/dogr-backend/api.md` 7).
//!
//! A call takes a snapshot under the core lock, then scans on a blocking thread without it, and stops between two
//! reads when its request is cancelled, so typing another letter in a Find panel ends the scan of the one before.

use super::*;
use crate::history::search::{Request, SCAN_BUDGET, search};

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
    let limit = p.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT) as usize;
    let (source, bounds) = snapshot(core, id)?;
    // Asked on this task: a blocking thread has no request to look at.
    let cancelled = crate::server::cancel_probe();
    let found = blocking(move || {
        let req = Request { needle: &p.query, limit, before: p.before, scan_lines: p.scan_lines, budget: SCAN_BUDGET };
        search(&source, bounds, &req, &cancelled).map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted => crate::server::cancelled(),
            _ => unreadable(e),
        })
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
