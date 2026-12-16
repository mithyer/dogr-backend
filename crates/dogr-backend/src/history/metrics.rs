//! How many rows stored lines take at a width, counted without laying them out.
//!
//! `reflow.rs` gives the rows themselves, and it paints every line into a scratch terminal, which is too slow to run
//! over a whole history just to learn how long the scrollbar is. This counts them from what the index already has: a
//! line's width in columns, and for a line with wide characters its width bitmap. The rule is the one `reflow.rs`
//! gets from libghostty, and `metrics/tests.rs` checks the two against each other.
//!
//! * `index.rs` keeps those widths of every segment in RAM, within a budget.
//! * `pass.rs` counts the rows of whole blocks of 1,024 lines at one width on a thread of its own, so a width nobody
//!   has asked for before costs one pass over the index, and a width asked for again costs nothing.
//! * Here are the per-width totals and the questions about them: how many rows, where does line N start, and which
//!   line is row R.
//!
//! The design is in `docs/dogr-backend/api.md` 4.3.

#[cfg(test)]
mod bench;
#[cfg(test)]
pub(crate) mod fixture;
pub mod index;
mod pass;

use super::{History, Stored, flags, line};
pub use index::IndexCache;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Lines in a block. Totals are kept per block, so a block is the unit a pass counts and a cached width stores.
pub const BLOCK: u64 = 1024;
/// RAM the width indexes of all terminals may take together.
pub const INDEX_BYTES: usize = 64 << 20;
/// Passes one terminal runs at once: a window dragged across many widths asks for a new one at every step, and the
/// oldest ask is the one nobody is waiting for any more.
pub const MAX_PASSES: usize = 4;
/// Widths whose totals one terminal keeps.
pub const MAX_WIDTHS: usize = 8;

/// The one index cache the product uses; tests make their own to see eviction.
static SHARED: LazyLock<Arc<IndexCache>> = LazyLock::new(|| IndexCache::new(INDEX_BYTES));
static NEXT_UID: AtomicU64 = AtomicU64::new(1);

/// The knobs of the row counts. The defaults are the product's; tests shrink them.
#[derive(Clone, Debug)]
pub struct Config {
    /// Where the segment indexes live.
    pub cache: Arc<IndexCache>,
    /// A pass nobody has asked about for this long stops (what it counted stays).
    pub idle: Duration,
    /// How long a pass waits after each block. Zero except in tests, which need a pass that takes a while.
    pub pause: Duration,
    /// How long a finished terminal's history stays open after its counts were last asked for. Longer than `idle`,
    /// so a viewer that reads a page between two asks does not lose its counts.
    pub keep: Duration,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            cache: SHARED.clone(),
            idle: Duration::from_secs(5),
            pause: Duration::ZERO,
            keep: Duration::from_secs(30),
        }
    }
}

/// Rows one stored line takes at a width.
///
/// * `display_cols` - the columns the line takes (`Stored::display_cols`).
/// * `wide` - the line's width bitmap as `line::wide_entries` returns it: the number of cell entries and one bit per
///   entry, `1` for a 2-column one. `None` for a line without wide cells.
/// * `cols` - the width in columns (at least 1).
///
/// Returns the number of rows, at least 1: a line with no text is one empty row. Exact at every width. At 1 each
/// entry is a row of its own (a wide one with its spacer, a joined one whole), which is what `reflow` lays out there.
// TEST: history/metrics/tests.rs
pub fn height(display_cols: u32, wide: Option<(usize, &[u8])>, cols: u16) -> u32 {
    let cols = u32::from(cols.max(1));
    if display_cols <= cols {
        return 1;
    }
    let Some((entries, bits)) = wide else { return display_cols.div_ceil(cols) };
    // Cells are put in a row one entry at a time. An entry that does not fit in what is left of the row starts the
    // next one, and a 2-column entry is the only kind that can be left over, so its row ends a column short.
    let (mut rows, mut at) = (1, 0);
    for i in 0..entries {
        let w = 1 + u32::from(bits.get(i / 8).is_some_and(|b| b >> (i % 8) & 1 == 1));
        if at > 0 && at + w > cols {
            rows += 1;
            at = 0;
        }
        at += w;
    }
    rows
}

/// Rows a line read back from disk or the buffer takes at a width (see [`height`]).
///
/// * `line` - the line.
/// * `cols` - the width in columns.
// TEST: history/metrics/tests.rs
pub fn stored_height(line: &Stored, cols: u16) -> u32 {
    // A flagged line whose blob is unreadable counts as narrow, the same as the index does.
    let wide = if line.flags & flags::HAS_WIDE != 0 { line::wide_entries(&line.style) } else { None };
    height(line.display_cols, wide, cols)
}

/// The row counts of one width.
struct Width {
    cols: u16,
    /// The block the first count is for. Blocks are aligned to multiples of `BLOCK` in seq, so a line is in the block
    /// `seq / BLOCK`; only whole blocks are counted, and the line before the first whole one are counted on demand.
    first: u64,
    /// Rows from block `first` through block `first + i`, for each block counted so far.
    cum: Arc<Vec<u64>>,
    /// A pass is running for this width.
    running: bool,
    /// The pass should stop at its next check (a newer ask needed its place).
    cancel: bool,
    /// The last pass ended on a disk error.
    failed: bool,
    /// The history was closed: the pass must leave nothing in the cache.
    closed: bool,
    /// When this width was last asked about.
    asked: Instant,
}

impl Width {
    /// What a viewer gets for this width as of `base..end`.
    fn layout(&self, base: u64, end: u64) -> Layout {
        Layout { cols: self.cols, base, end, first: self.first, cum: self.cum.clone() }
    }

    /// Whole blocks remain to be counted at `end`.
    fn behind(&self, end: u64) -> bool {
        (self.first + self.cum.len() as u64 + 1) * BLOCK <= end
    }

    /// Forget the blocks that lie before `base` (the history lost its oldest lines).
    fn rebase(&mut self, base: u64) {
        let wanted = base.div_ceil(BLOCK);
        if wanted <= self.first {
            return;
        }
        let gone = ((wanted - self.first) as usize).min(self.cum.len());
        if gone > 0 {
            let cum = Arc::make_mut(&mut self.cum);
            let before = cum[gone - 1];
            cum.drain(..gone);
            cum.iter_mut().for_each(|c| *c -= before);
        }
        self.first = wanted;
    }

    /// Add the next block's rows.
    fn push(&mut self, rows: u64) {
        let cum = Arc::make_mut(&mut self.cum);
        cum.push(cum.last().copied().unwrap_or(0) + rows);
    }

    /// Give up on the blocks up to and including `block` (their lines are gone) and count on from the next one.
    fn skip(&mut self, block: u64) {
        Arc::make_mut(&mut self.cum).clear();
        self.first = block + 1;
    }

    /// The share of the whole blocks at `end` that is counted, 0 to 1.
    fn progress(&self, end: u64) -> f32 {
        let wanted = (end / BLOCK).saturating_sub(self.first);
        if wanted == 0 { 1.0 } else { (self.cum.len() as f32 / wanted as f32).min(1.0) }
    }
}

/// One width's counts, shared with its pass thread.
struct Cell {
    state: Mutex<Width>,
    /// Notified when a block is counted or the pass ends.
    moved: Condvar,
}

impl Cell {
    fn lock(&self) -> MutexGuard<'_, Width> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// What a viewer gets when it asks for the rows at a width.
pub enum Answer {
    /// Every whole block is counted; the totals and positions can be had from the layout.
    Ready(Layout),
    /// The pass is still running: the share done, 0 to 1.
    Building(f32),
    /// The pass hit a disk error; asking again tries again.
    Failed,
}

/// The row counts of one history, at the widths viewers have asked for.
// TEST: history/metrics/tests.rs
pub struct Metrics {
    /// Tells this history's indexes apart from those of any other, past or present.
    uid: u64,
    cfg: Config,
    /// The widths kept, in no order.
    widths: Mutex<Vec<Arc<Cell>>>,
}

impl Metrics {
    pub fn new(cfg: Config) -> Metrics {
        Metrics { uid: NEXT_UID.fetch_add(1, Ordering::Relaxed), cfg, widths: Mutex::new(Vec::new()) }
    }

    /// Passes running now.
    pub fn running(&self) -> usize {
        self.widths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|c| c.lock().running)
            .count()
    }

    /// Some width was asked about within `Config::keep`: a viewer is still using the counts, so the history of a finished
    /// terminal is worth keeping open for it (the counts and a pass that is building live in the open history).
    // TEST: history/metrics/tests.rs[counts_are_in_use_until_nobody_has_asked_for_the_keep_time], runtime/tests.rs[a_finished_terminals_history_stays_open_only_while_its_counts_are_asked]
    pub fn in_use(&self) -> bool {
        let widths = self.widths.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        widths.iter().any(|c| c.lock().asked.elapsed() < self.cfg.keep)
    }

    /// The layout of a width that is already counted, or `None`: unlike `ask` it never starts a pass and never waits.
    /// Asking counts as a use of the width, as `ask` does.
    ///
    /// * `history` - the history to count.
    /// * `cols` - the width in columns.
    // TEST: history/metrics/tests.rs[peek_gives_a_counted_width_and_never_starts_a_pass]
    pub fn peek(&self, history: &History, cols: u16) -> Option<Layout> {
        let cell = self
            .widths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|c| c.lock().cols == cols)?
            .clone();
        let mut w = cell.lock();
        let (base, end) = (history.visible_from(), history.next_seq());
        w.rebase(base);
        let counted = !w.behind(end);
        counted.then(|| {
            w.asked = Instant::now();
            w.layout(base, end)
        })
    }

    /// The history is closed: stop every pass and drop its indexes.
    pub fn close(&self) {
        for cell in self.widths.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..) {
            let mut w = cell.lock();
            (w.cancel, w.closed) = (true, true);
            drop(w);
            cell.moved.notify_all();
        }
        self.cfg.cache.forget(self.uid);
    }

    /// Ask for the rows at a width. Starts a pass when whole blocks are not counted yet and waits for it a while.
    ///
    /// * `history` - the history to count. A pass keeps no hold on it: one that outlives its terminal stops.
    /// * `cols` - the width in columns.
    /// * `wait` - how long to wait for the pass before answering that it is still building.
    ///
    /// Returns the layout when the width is counted, else how far the pass is. Blocks the caller's thread, so call it
    /// off the async runtime.
    // TEST: history/metrics/tests.rs[a_width_is_counted_once_and_extended_as_lines_arrive, a_slow_pass_answers_building_with_its_progress_and_goes_on]
    pub fn ask(&self, history: &Arc<History>, cols: u16, wait: Duration) -> Answer {
        let deadline = Instant::now() + wait;
        let cell = self.cell(cols);
        let needs_pass = {
            let mut w = cell.lock();
            w.asked = Instant::now();
            w.cancel = false;
            w.rebase(history.visible_from());
            !w.running && w.behind(history.next_seq())
        };
        // Room for one more pass: the passes it tells to stop count until they have, so wait for them (no longer than
        // the caller waits). Without room the answer is that the count has not started, and the caller asks again.
        // TEST: history/metrics/tests.rs[rapid_width_asks_never_exceed_max_passes]
        let room = !needs_pass || self.make_room(&cell, deadline);
        let mut w = cell.lock();
        loop {
            let (base, end) = (history.visible_from(), history.next_seq());
            // Someone is waiting for the pass, so it is not idle, however long the wait takes.
            w.asked = Instant::now();
            w.rebase(base);
            if std::mem::take(&mut w.failed) {
                return Answer::Failed;
            }
            if !w.behind(end) {
                return Answer::Ready(w.layout(base, end));
            }
            if !w.running {
                if !room {
                    return Answer::Building(w.progress(end));
                }
                w.running = true;
                if !self.spawn(history, &cell) {
                    w.running = false;
                    return Answer::Building(w.progress(end));
                }
            }
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Answer::Building(w.progress(end));
            };
            w = cell.moved.wait_timeout(w, left).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
    }

    /// The cell of a width, made when there is none. Past `MAX_WIDTHS` the least recently asked ones that are not
    /// running go, until there is room (a burst of widths can leave more than the cap, as running ones stay).
    // TEST: history/metrics/tests.rs[cached_widths_return_to_max_widths_after_burst]
    fn cell(&self, cols: u16) -> Arc<Cell> {
        let mut widths = self.widths.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(c) = widths.iter().find(|c| c.lock().cols == cols) {
            return c.clone();
        }
        while widths.len() >= MAX_WIDTHS
            && let Some(at) =
                (0..widths.len()).filter(|&i| !widths[i].lock().running).min_by_key(|&i| widths[i].lock().asked)
        {
            widths.swap_remove(at);
        }
        let cell = Arc::new(Cell {
            state: Mutex::new(Width {
                cols,
                first: 0,
                cum: Arc::new(Vec::new()),
                running: false,
                cancel: false,
                failed: false,
                closed: false,
                asked: Instant::now(),
            }),
            moved: Condvar::new(),
        });
        widths.push(cell.clone());
        cell
    }

    /// Before `cell` starts a pass: if `MAX_PASSES` would run, tell the ones asked about longest ago to stop, and
    /// wait until they have.
    ///
    /// * `cell` - the width that is about to start a pass.
    /// * `deadline` - the latest to wait until.
    ///
    /// Returns whether there is room by then. Best effort for one caller: two that ask at the same moment may both take
    /// the last place.
    fn make_room(&self, cell: &Arc<Cell>, deadline: Instant) -> bool {
        // The widths lock is not held while waiting: other askers need it to find their width.
        let mut running: Vec<Arc<Cell>> = {
            let widths = self.widths.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            widths.iter().filter(|c| !Arc::ptr_eq(c, cell) && c.lock().running).cloned().collect()
        };
        // A pass already told to stop is still running until it has: those go first, then the oldest asked.
        running.sort_by_key(|c| {
            let w = c.lock();
            (!w.cancel, w.asked)
        });
        let extra = (running.len() + 1).saturating_sub(MAX_PASSES);
        for c in running.into_iter().take(extra) {
            let mut w = c.lock();
            w.cancel = true;
            while w.running {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else { return false };
                w = c.moved.wait_timeout(w, left).unwrap_or_else(std::sync::PoisonError::into_inner).0;
            }
        }
        true
    }

    /// Start the pass thread of a width. Returns false when no thread could be made.
    fn spawn(&self, history: &Arc<History>, cell: &Arc<Cell>) -> bool {
        let (weak, cell, cfg, uid) = (Arc::downgrade(history), cell.clone(), self.cfg.clone(), self.uid);
        std::thread::Builder::new()
            .name("history-metrics".into())
            .spawn(move || pass::run(&weak, &cell, &cfg, uid))
            .is_ok()
    }
}

/// The counted rows of one history at one width, as of a moment: every whole block is counted, the lines before the
/// first whole block (the head) and after the last (the tail, under a block) are counted from the lines on each
/// question. Row 0 is the first row of the first line that is not cut.
pub struct Layout {
    cols: u16,
    /// The first readable seq, and the seq after the last line, when the layout was made.
    base: u64,
    end: u64,
    first: u64,
    cum: Arc<Vec<u64>>,
}

/// Where the lines of a layout are counted from: the head, the counted blocks and the tail, as seq ranges.
struct Parts {
    head: (u64, u64),
    blocks: (u64, u64),
    tail: (u64, u64),
}

impl Layout {
    /// The first readable seq when the layout was made: row 0 is the first row of that line. A cut after a reader took
    /// its bounds moves it, so a reader compares it with its own.
    pub fn base(&self) -> u64 {
        self.base
    }

    fn parts(&self) -> Parts {
        let from = (self.first * BLOCK).min(self.end);
        let to = ((self.first + self.cum.len() as u64) * BLOCK).max(from).min(self.end);
        Parts { head: (self.base, from), blocks: (from, to), tail: (to, self.end) }
    }

    /// Rows of each line of `lo..hi`.
    fn lines(&self, history: &History, (lo, hi): (u64, u64)) -> io::Result<Vec<u32>> {
        if lo >= hi {
            return Ok(Vec::new());
        }
        let lines = history.read(lo, (hi - lo) as usize)?;
        // Lines evicted since the layout was made leave a short read: say so rather than count a different history.
        if lines.len() as u64 != hi - lo || lines[0].seq != lo {
            return Err(io::Error::new(io::ErrorKind::NotFound, "history lines were evicted"));
        }
        Ok(lines.iter().map(|l| stored_height(l, self.cols)).collect())
    }

    fn sum(&self, history: &History, range: (u64, u64)) -> io::Result<u64> {
        Ok(self.lines(history, range)?.iter().map(|&h| u64::from(h)).sum())
    }

    /// Rows of all the lines.
    ///
    /// * `history` - the history this was made for.
    ///
    /// Returns the total, or an error when lines went missing since the layout was made.
    // TEST: history/metrics/tests.rs[the_layout_totals_and_places_match_a_full_reflow]
    pub fn total(&self, history: &History) -> io::Result<u64> {
        let p = self.parts();
        Ok(self.sum(history, p.head)? + self.cum.last().copied().unwrap_or(0) + self.sum(history, p.tail)?)
    }

    /// The row where a line starts.
    ///
    /// * `history` - the history this was made for.
    /// * `seq` - the line, from the first readable one to the end (the end is the row after the last).
    // TEST: history/metrics/tests.rs[the_layout_totals_and_places_match_a_full_reflow]
    pub fn row_of(&self, history: &History, seq: u64) -> io::Result<u64> {
        Ok(self.rows_of(history, &[seq])?[0])
    }

    /// The rows where several lines start, reading each stretch of lines once however many of them are in it: a page
    /// of search matches costs the blocks it sits in, not a block each.
    ///
    /// * `history` - the history this was made for.
    /// * `seqs` - the lines, as `row_of` takes them, in any order.
    ///
    /// Returns the rows in the order of `seqs`, or an error when lines went missing since the layout was made.
    // TEST: history/metrics/tests.rs[the_layout_totals_and_places_match_a_full_reflow]
    pub fn rows_of(&self, history: &History, seqs: &[u64]) -> io::Result<Vec<u64>> {
        let p = self.parts();
        // The rows of each line of a stretch (the head, one block, or the tail), kept once read.
        let mut read: HashMap<(u64, u64), Vec<u32>> = HashMap::new();
        let mut rows_in = |stretch: (u64, u64), upto: u64| -> io::Result<u64> {
            let heights = match read.entry(stretch) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(self.lines(history, stretch)?),
            };
            Ok(heights[..(upto - stretch.0) as usize].iter().map(|&h| u64::from(h)).sum())
        };
        let counted = self.cum.last().copied().unwrap_or(0);
        let mut head = None;
        let mut out = Vec::with_capacity(seqs.len());
        for &seq in seqs {
            let seq = seq.clamp(self.base, self.end);
            if seq < p.head.1 {
                out.push(rows_in(p.head, seq)?);
                continue;
            }
            let head = match head {
                Some(rows) => rows,
                None => *head.insert(rows_in(p.head, p.head.1)?),
            };
            out.push(if seq < p.blocks.1 {
                // Inside a counted block: the blocks before it, then its lines before this one.
                let b = (seq / BLOCK - self.first) as usize;
                let lo = (self.first + b as u64) * BLOCK;
                let before = if b == 0 { 0 } else { self.cum[b - 1] };
                head + before + rows_in((lo, lo + BLOCK), seq)?
            } else {
                head + counted + rows_in(p.tail, seq)?
            });
        }
        Ok(out)
    }

    /// The line and the row of it that sit at a row.
    ///
    /// * `history` - the history this was made for.
    /// * `row` - counted from 0 at the first readable line.
    ///
    /// Returns `(seq, sub_wrap)`, or `None` when the row is past the last line.
    // TEST: history/metrics/tests.rs[the_layout_totals_and_places_match_a_full_reflow]
    pub fn locate(&self, history: &History, row: u64) -> io::Result<Option<(u64, u32)>> {
        let p = self.parts();
        let head = self.lines(history, p.head)?;
        let head_rows: u64 = head.iter().map(|&h| u64::from(h)).sum();
        if row < head_rows {
            return Ok(scan(&head, p.head.0, row));
        }
        let (row, counted) = (row - head_rows, self.cum.last().copied().unwrap_or(0));
        if row < counted {
            // The first block whose running total passes the row holds it.
            let b = self.cum.partition_point(|&c| c <= row);
            let before = if b == 0 { 0 } else { self.cum[b - 1] };
            let lo = (self.first + b as u64) * BLOCK;
            return Ok(scan(&self.lines(history, (lo, lo + BLOCK))?, lo, row - before));
        }
        Ok(scan(&self.lines(history, p.tail)?, p.tail.0, row - counted))
    }
}

/// The line that holds a row, given the rows of the lines from `first_seq` on.
///
/// * `heights` - the rows of each line.
/// * `first_seq` - the seq of the first line.
/// * `row` - counted from 0 at the first line's first row.
///
/// Returns `(seq, sub_wrap)`, or `None` when the row is past the last line.
pub fn scan(heights: &[u32], first_seq: u64, mut row: u64) -> Option<(u64, u32)> {
    for (i, &h) in heights.iter().enumerate() {
        if row < u64::from(h) {
            return Some((first_seq + i as u64, row as u32));
        }
        row -= u64::from(h);
    }
    None
}

#[cfg(test)]
mod tests;
