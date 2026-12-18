//! Text search over a terminal's lines, newest first.
//!
//! The deciding is plain code over the `Lines` the pager reads, so it tests without a terminal: the caller owns the
//! locking, the disk and the thread. A call looks at a range of lines and says where it stopped (`next_before`), and
//! the caller asks again from there, so the server keeps nothing between calls. The design is in
//! `docs/dogr-backend/api.md` 7.

use super::Stored;
use super::pager::{Bounds, Lines};
use super::reflow::sub_wrap_of;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::io;

/// A place in the lines: matches that start before this byte of this line, or in an older line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cursor {
    /// The line.
    pub seq: u64,
    /// A byte of the line's text. Matches that start at or after it are not wanted; 0 wants none of the line.
    pub byte_offset: u32,
}

/// One match, with what a viewer needs to show it and to jump to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Hit {
    /// The line the match is in.
    pub seq: u64,
    /// Where the match starts in the line's text, in bytes.
    pub byte_start: u32,
    /// Where the match ends in the line's text, in bytes.
    pub byte_end: u32,
    /// The text around the match, ready to show: a few characters before it and after it, with `…` where the line
    /// goes on.
    pub preview: String,
    /// Where the match starts in `preview`, in bytes.
    pub preview_start: u32,
    /// Where the match ends in `preview`, in bytes.
    pub preview_end: u32,
    /// The wrapped row of the line the match starts in, counted from 0 at the width the call asked about: the
    /// `sub_wrap` of the match's anchor. Only with a width, and left out when the terminal did not put every
    /// character of the line in a cell (the row could not be told).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_wrap: Option<u32>,
    /// The match's row in the numbering of the scrollbar at that width. Filled in by the caller, which knows the
    /// counts; the search leaves it empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visual_row: Option<u64>,
}

/// What to look for and how far.
pub struct Request<'a> {
    /// The text to find, or the regular expression when `regex` is set. Not empty.
    pub needle: &'a str,
    /// Read `needle` as a regular expression (Rust `regex` syntax, matched case-insensitively against one line's
    /// text) instead of a literal.
    pub regex: bool,
    /// The most matches to return; 0 counts instead.
    pub limit: usize,
    /// The width to tell wrapped rows at (at least 1); `None` leaves `Hit::sub_wrap` out.
    pub cols: Option<u16>,
    /// Only matches before this place; `None` starts at the newest line.
    pub before: Option<Cursor>,
    /// The most lines the cursor may move; `None` is only the budget.
    pub scan_lines: Option<u64>,
    /// The text, in bytes, after which the scan stops at the end of the line it is in.
    pub budget: u64,
}

/// What a call found and where it stopped.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The matches, newest first; empty for a count.
    pub hits: Vec<Hit>,
    /// The matches the scan saw; for a count, that is the answer.
    pub found: u64,
    /// Where to go on from; `None` when `done`.
    pub next_before: Option<Cursor>,
    /// How many lines the cursor moved, from the line below the one it started in to the one it stopped in.
    pub scanned_lines: u64,
    /// The scan reached the oldest line and found no match more than `limit`.
    pub done: bool,
}

/// The text a call may scan before it stops.
pub const SCAN_BUDGET: u64 = 32 << 20;

/// How many lines are read at a time. A call is cancelled between two reads, and a read holds this many lines.
const CHUNK_LINES: u64 = 256;
/// How many characters of a line a preview shows before the match and after it.
const PREVIEW_BEFORE: usize = 40;
const PREVIEW_AFTER: usize = 80;
/// How many characters of the match itself a preview keeps. A literal is never longer (the query is at most 1,024
/// bytes), but a regular expression can match a whole line, and a preview must stay a few lines of text.
const PREVIEW_MATCH: usize = 1024;
/// The largest compiled program, and the largest lazy-DFA cache, of a regular expression, in bytes: a query that would
/// need more is refused instead of costing the core memory. The default (10 MiB) is for programs a person wrote.
const REGEX_SIZE_LIMIT: usize = 1 << 20;
/// What a preview shows where the line goes on.
const ELLIPSIS: &str = "\u{2026}";

/// Where the non-overlapping occurrences of `needle` are in `text`, left to right.
///
/// * `text` - the line.
/// * `needle` - the text to find, lowercased in ASCII and not empty.
///
/// Returns the `(start, end)` bytes. ASCII letters match in either case and every other byte matches itself, so a
/// match starts and ends on a character boundary: the needle is whole characters, and a byte of a character is
/// never an ASCII one.
fn occurrences(text: &str, needle: &[u8]) -> Vec<(usize, usize)> {
    let hay = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at + needle.len() <= hay.len() {
        if hay[at..at + needle.len()].iter().zip(needle).all(|(h, n)| h.to_ascii_lowercase() == *n) {
            out.push((at, at + needle.len()));
            at += needle.len();
        } else {
            at += 1;
        }
    }
    out
}

/// How a call finds the matches of its query in a line.
enum Matcher {
    /// A literal, lowercased in ASCII (see [`occurrences`]).
    Literal(Vec<u8>),
    /// A regular expression, built case-insensitive and with a size limit.
    Regex(regex::Regex),
}

impl Matcher {
    /// The matcher of a query.
    ///
    /// * `query` - the text, or the expression when `regex` is set.
    /// * `regex` - whether `query` is a regular expression.
    ///
    /// Returns the matcher, or the reason the expression is not one this core accepts (a syntax error, or a program
    /// over [`REGEX_SIZE_LIMIT`]).
    fn new(query: &str, regex: bool) -> Result<Matcher, regex::Error> {
        if !regex {
            return Ok(Matcher::Literal(query.to_ascii_lowercase().into_bytes()));
        }
        regex::RegexBuilder::new(query)
            .case_insensitive(true)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map(Matcher::Regex)
    }

    /// Where the matches are in a line, left to right and not overlapping.
    ///
    /// * `text` - the line.
    ///
    /// Returns the `(start, end)` bytes. A regular expression's empty matches (`a*` between two letters) are left out:
    /// there is nothing to show or to jump to. The same line always gives the same matches, which is what lets a
    /// cursor inside a line (`Cursor::byte_offset`) continue a search with no gap and no repeat.
    fn spots(&self, text: &str) -> Vec<(usize, usize)> {
        match self {
            Matcher::Literal(needle) => occurrences(text, needle),
            Matcher::Regex(re) => re.find_iter(text).filter(|m| !m.is_empty()).map(|m| (m.start(), m.end())).collect(),
        }
    }
}

/// The match as a viewer shows it.
///
/// * `line` - the line.
/// * `start`, `end` - where the match is in it.
/// * `cols` - the width to tell its wrapped row at, if any.
fn hit(line: &Stored, start: usize, end: usize, cols: Option<u16>) -> Hit {
    let text = &line.text;
    // Back and forward by characters, so a character is never cut. A match longer than `PREVIEW_MATCH` characters is
    // shown by its first part: `byte_end` still says where it really ends.
    let from = text[..start].char_indices().rev().nth(PREVIEW_BEFORE - 1).map_or(0, |(i, _)| i);
    let shown_end = text[start..end].char_indices().nth(PREVIEW_MATCH).map_or(end, |(i, _)| start + i);
    let to = text[shown_end..].char_indices().nth(PREVIEW_AFTER).map_or(text.len(), |(i, _)| shown_end + i);
    let head = if from > 0 { ELLIPSIS } else { "" };
    let tail = if to < text.len() { ELLIPSIS } else { "" };
    let preview_start = head.len() + (start - from);
    Hit {
        seq: line.seq,
        byte_start: start as u32,
        byte_end: end as u32,
        preview: format!("{head}{}{tail}", &text[from..to]),
        preview_start: preview_start as u32,
        preview_end: (preview_start + (shown_end - start)) as u32,
        sub_wrap: cols.and_then(|cols| sub_wrap_of(line, cols, start)),
        visual_row: None,
    }
}

/// Search the lines.
///
/// * `lines` - where the lines are read from.
/// * `bounds` - which lines there are.
/// * `req` - what to look for.
/// * `cancelled` - asked before every chunk of lines is read; `true` ends the call with `ErrorKind::Interrupted`.
///
/// Returns what was found and where it stopped. A regular expression that does not compile is an
/// `ErrorKind::InvalidInput` error, with the reason as its message.
// TEST: history/search/tests.rs
pub fn search(lines: &dyn Lines, bounds: Bounds, req: &Request, cancelled: &dyn Fn() -> bool) -> io::Result<Outcome> {
    let matcher = Matcher::new(req.needle, req.regex)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, format!("not a regular expression: {e}")))?;
    let mut out = Outcome { hits: Vec::new(), found: 0, next_before: None, scanned_lines: 0, done: true };
    // Where the scan starts, as the end of the lines it may read, and where it counts lines from. The cursor's own line
    // is not counted (the call that made the cursor counted it), and a cursor at a line's first byte wants nothing of
    // that line. A cursor past the newest line is no cursor.
    let (origin, mut offset, mut hi) = match req.before {
        Some(c) if c.seq < bounds.end && c.byte_offset > 0 => (c.seq, Some(c.byte_offset as usize), c.seq + 1),
        Some(c) if c.seq < bounds.end => (c.seq, None, c.seq),
        _ => (bounds.end, None, bounds.end),
    };
    let mut bytes = 0u64;
    while hi > bounds.base {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "the search was cancelled"));
        }
        let lo = bounds.base.max(hi.saturating_sub(CHUNK_LINES));
        let chunk = match lines.read(lo, hi) {
            Ok(chunk) => chunk,
            // The oldest lines were evicted since the snapshot: they cannot be searched any more, so what is found is
            // all there is. Any other error is a failed read, and says so.
            // TEST: history/search/tests.rs[eviction_mid_scan_returns_found_hits_instead_of_failing]
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                out.scanned_lines = origin.saturating_sub(hi);
                return Ok(out);
            }
            Err(e) => return Err(e),
        };
        if chunk.len() as u64 != hi - lo || chunk[0].seq != lo {
            return Err(io::Error::other("the history changed while it was read"));
        }
        for line in chunk.iter().rev() {
            bytes += line.text.len() as u64;
            let mut spots = matcher.spots(&line.text);
            // Only the cursor's own line, which is the first one read, has a part that is not wanted.
            if let Some(offset) = offset.take() {
                spots.retain(|(start, _)| *start < offset);
            }
            out.found += spots.len() as u64;
            if req.limit > 0 {
                for &(start, end) in spots.iter().rev() {
                    out.hits.push(hit(line, start, end, req.cols));
                    if out.hits.len() > req.limit {
                        // One more than a page: the page is full and there is more, and its oldest match is where
                        // the next page starts.
                        out.hits.truncate(req.limit);
                        let oldest = &out.hits[req.limit - 1];
                        out.next_before = Some(Cursor { seq: oldest.seq, byte_offset: oldest.byte_start });
                        out.scanned_lines = origin - oldest.seq;
                        out.done = false;
                        return Ok(out);
                    }
                }
            }
            let moved = origin - line.seq;
            if line.seq == bounds.base {
                out.scanned_lines = moved;
                return Ok(out);
            }
            if bytes >= req.budget || req.scan_lines.is_some_and(|n| moved >= n) {
                out.next_before = Some(Cursor { seq: line.seq, byte_offset: 0 });
                out.scanned_lines = moved;
                out.done = false;
                return Ok(out);
            }
        }
        hi = lo;
    }
    // Nothing was older than the cursor, or there are no lines.
    Ok(out)
}

#[cfg(test)]
mod tests;
