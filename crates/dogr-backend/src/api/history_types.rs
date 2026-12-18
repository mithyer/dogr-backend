//! Params and results of `terminal.history.metrics`, `terminal.history.fetch`, `terminal.history.copy` and
//! `terminal.history.search` (`docs/dogr-backend/api.md` 4.1 to 4.3 and 7).

use crate::history::pager::Anchor;
use crate::history::search::{Cursor, Hit};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Rows centered on a row: set exactly one of `anchor` and `visual_row`.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistoryAround {
    /// The row to center on, by its place in a line.
    pub anchor: Option<Anchor>,
    /// The row to center on by its number from 0 at the oldest row, as a scrollbar counts (`cols` is the width the rows are counted at). The
    /// width must be counted already: while `metrics` still says `building` this is `unavailable`. A number past the
    /// last row centers on the newest row.
    pub visual_row: Option<u64>,
}

/// Which rows to fetch: set exactly one of `before`, `after`, `around` and `tail`.
#[derive(Serialize, Deserialize, JsonSchema, Default)]
pub struct HistoryTarget {
    /// The rows right above this anchor, oldest first.
    pub before: Option<Anchor>,
    /// The rows right below this anchor, oldest first.
    pub after: Option<Anchor>,
    /// The rows around an anchor, which is in the page.
    pub around: Option<HistoryAround>,
    /// The newest rows.
    pub tail: Option<bool>,
    /// With `tail`: end the page this many rows above the newest, counted at `scroll_cols`.
    pub scroll_up: Option<u64>,
    /// With `scroll_up`: the width the rows were counted at; default `cols`. The place found is moved to `cols` by
    /// its offset in its line, so a viewer whose own grid has this width lands on the same text.
    pub scroll_cols: Option<u16>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistoryMetricsParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// The viewer's width in columns, at least 1.
    pub cols: u16,
    /// The viewer's height. The count does not depend on it; a viewer sends the same two numbers it sends `fetch`.
    pub rows: u16,
}

/// What the core saw when it was asked for the counts.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryState {
    /// The rows are counted.
    Ok,
    /// The terminal is losing lines (a disk that fails or is too slow): the rows are counted, but those are only
    /// the lines that were kept. It ends when writes succeed again.
    Gap,
    /// The terminal has no stored history (`history_disk_mb = 0`): there is nothing to count.
    Disabled,
    /// The count at this width is still running (a new width, a long history, indexes that had to be read again):
    /// ask again with the same numbers in about 250 ms and it joins the running count. `progress` says how far.
    Building,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistoryMetricsResult {
    /// The rows of the stored lines and the live screen at `cols`; left out unless `state` is `ok` or `gap`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_visual_rows: Option<u64>,
    /// The first line that can be read: older ones were evicted or cleared.
    pub base_seq: u64,
    /// Lines from this number on are not stored yet (on the live screen), so their rows can still change.
    pub live_start_seq: u64,
    /// A full-screen program has the alternate screen up: nothing of it is stored, and no rows are counted for it.
    pub alt_screen: bool,
    /// What was observed.
    pub state: HistoryState,
    /// With `building`: the share of the count done, 0 to 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f32>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistoryFetchParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// The viewer's width in columns, at least 1. Rows are laid out for it.
    pub cols: u16,
    /// The viewer's height; the page has this many rows unless `limit` says otherwise.
    pub rows: u16,
    /// Which rows.
    pub target: HistoryTarget,
    /// The most rows to return, at most 512. Default `rows`.
    pub limit: Option<u32>,
    /// The most the page may cost a viewer that keeps it, at least 1, counted as `docs/dogr-backend/api.md` 4.3 says
    /// (64 bytes a row, 48 a run, the text, and a link's text each time a run uses it). A page over it is cut at the
    /// end away from the place asked for, and `has_more_before` or `has_more_after` says rows were left out, so the
    /// next call starts from `head_anchor` or `tail_anchor`. One row always stays. Default: no limit but `limit`.
    /// A core older than the feature `history_fetch_options` ignores it.
    // TEST: tests/history_fetch.rs[the_schema_says_a_budget_is_at_least_one_byte]
    #[schemars(range(min = 1))]
    pub max_bytes: Option<u32>,
    /// Only the text: no styles and no links. Every row is one run of style 0 (the default style, the only entry of
    /// `styles`; an empty row has no run), and `links` is empty. For a search preview or a copy, which need no colors; it also costs far less
    /// where the page is many-colored. Default `false`. A core older than `history_fetch_options` ignores it.
    pub plain: Option<bool>,
}

/// A color as the program set it. The viewer picks the real color from its own theme.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HistoryColor {
    /// The viewer's default color.
    Default,
    /// An entry of the 256 color palette.
    Ansi(u8),
    /// True color: red, green, blue.
    Rgb([u8; 3]),
}

/// How a run of text looks. Runs point to these by index.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq, Eq)]
pub struct HistoryStyle {
    /// Text color.
    pub fg: HistoryColor,
    /// Background color; `null` for none.
    pub bg: Option<HistoryColor>,
    /// Bits: 1 bold, 2 italic, 4 faint, 8 blink, 16 inverse, 32 invisible, 64 strikethrough, 128 overline, and in
    /// bits 8 to 10 the underline (0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed).
    pub flags: u16,
    /// Underline color; left out when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uc: Option<HistoryColor>,
}

/// Text that looks the same all through.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq, Eq)]
pub struct HistoryRun {
    /// The text. A wide character is one character here and takes two columns.
    pub text: String,
    /// Its style: an index into `styles`.
    pub s: u32,
    /// Its link: an index into `links`; left out when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub l: Option<u32>,
}

/// One row at the width asked for.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    /// The line the row belongs to.
    pub seq: u64,
    /// Which row of the line this is, from 0.
    pub sub_wrap: u32,
    /// The line goes on in the next row.
    pub wrapped_next: bool,
    /// The columns the runs' text takes, so a viewer can check its own width against the core's. A row that ends
    /// its line stops at its last written cell.
    pub cells: u32,
    /// The text, in order.
    pub runs: Vec<HistoryRun>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistoryFetchResult {
    /// Every style the rows use, each once.
    pub styles: Vec<HistoryStyle>,
    /// Every link the rows use, each once.
    pub links: Vec<String>,
    /// The page, oldest row first.
    pub rows: Vec<HistoryRow>,
    /// The first row's anchor; left out for an empty page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_anchor: Option<Anchor>,
    /// The last row's anchor; left out for an empty page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail_anchor: Option<Anchor>,
    /// There are older rows than the page.
    pub has_more_before: bool,
    /// There are newer rows than the page.
    pub has_more_after: bool,
    /// Lines from this number on are not stored yet (on the live screen), so their rows can still change.
    pub live_start_seq: u64,
    /// The anchor asked for was older than what is kept: the page is what is left, from the oldest row.
    pub clamped: bool,
    /// The number of the page's first row, from 0 at the oldest row (the scrollbar's coordinate; `metrics` counts the
    /// same rows). Left out when the width is not counted yet and for an empty page: the counts are
    /// never started for it, ask `metrics`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_visual_row: Option<u64>,
    /// The rows of the whole terminal at `cols`, as `metrics` gives them; left out when `first_visual_row` could not
    /// be.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_visual_rows: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistoryCopyParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// The width the selection was made at, at least 1.
    pub cols: u16,
    /// The row the selection starts on.
    pub start_anchor: Anchor,
    /// The first column of the selection, in that row.
    pub start_col: u16,
    /// The row the selection ends on.
    pub end_anchor: Anchor,
    /// The last column of the selection, in that row: its cell is part of the selection.
    pub end_col: u16,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistoryCopyResult {
    /// The text: rows of one line joined, a newline between lines. A start after the end is swapped.
    pub text: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistorySearchParams {
    /// The terminal: `t7`, a name, or `machine/t7`.
    pub terminal: String,
    /// The text to find, at most 1,024 bytes. A literal, matched byte for byte except that ASCII letters match in
    /// either case: the rule of the viewer's own search, so a match found here is one the viewer finds. With `regex`
    /// it is a regular expression instead.
    pub query: String,
    /// Read `query` as a regular expression (Rust `regex` syntax, feature `regex_search`) and match it against each
    /// line's text, case-insensitively (write `(?-i)` to make it exact). A match never spans two lines, and an empty
    /// match is not one. An expression that does not compile, or that needs more than 1 MiB of program, is
    /// `invalid_params`. A core older than the feature `regex_search` ignores it and searches for the text itself.
    /// Default `false`.
    pub regex: Option<bool>,
    /// Only matches before this place, which is the `next_before` of the call before. Default: from the newest line.
    pub before: Option<Cursor>,
    /// The width the viewer shows the terminal at, at least 1. With it each match says which wrapped row of its line
    /// it starts in (`sub_wrap`), and, when the rows at this width are counted already, its row in the scrollbar's
    /// numbering (`visual_row`). It never starts a count: an uncounted width leaves `visual_row` out.
    pub cols: Option<u16>,
    /// The most matches to return, at most 1,000. Default 200. `0` returns none and only counts (`found`).
    pub limit: Option<u32>,
    /// The most lines the call may move through, at least 1: the size of a window of the search. The search of a
    /// window that found nothing more is `done: false` with a `next_before`, which starts the next window. Default:
    /// no range of its own, only the limit on the text one call reads.
    pub scan_lines: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HistorySearchResult {
    /// The matches, newest first; in a line, the one nearer its end first. At most `limit`.
    pub items: Vec<Hit>,
    /// With `limit: 0`: the matches the call's range held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub found: Option<u64>,
    /// Where the search goes on: send it as `before`. Left out when `done`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<Cursor>,
    /// How many lines the call moved through, counted the way `scan_lines` is. A call that stopped short of its
    /// `scan_lines` (it read as much text as it may, or it found a full page) is continued with what is left.
    pub scanned_lines: u64,
    /// The search reached the oldest line and there is no match more than `limit`. Not `done` with fewer than
    /// `limit` items: the call stopped at the end of its range or its text limit, ask again from `next_before`.
    pub done: bool,
}
