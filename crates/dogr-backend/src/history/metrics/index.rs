//! The width index: every line of a segment as the row count needs it, kept in RAM so that counting rows at a new
//! width does not read the text again.
//!
//! A line costs 4 bytes (its columns, with a flag bit when it has wide cells), and a line with wide cells also a
//! width bitmap read from its `.style` blob. One index per segment lives in a [`IndexCache`] shared by every terminal
//! and every width, which drops the least recently used past a byte budget; an evicted one is built again from the
//! `.idx` and `.style` files when a pass reaches it. The design is in `docs/dogr-backend/api.md` 4.3.

use super::super::{flags, line, store};
use super::height;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// Set in a line's columns when it has wide cells (and so an entry in `SegIndex::wide`).
const WIDE: u32 = 1 << 31;
/// Lines read from the files in one go.
const CHUNK: u64 = 4096;

/// Where the width bitmap of one wide line is.
#[derive(Debug)]
struct WideLine {
    /// The line's position in the segment.
    line: u32,
    /// Cell entries, which is the number of bits.
    entries: u32,
    /// Where its bits start in `SegIndex::bits`.
    at: u32,
}

/// The lines of one segment, from its first line up to the last one that was on disk when it was last extended.
#[derive(Debug)]
pub struct SegIndex {
    /// The seq of line 0.
    start: u64,
    /// Per line: its columns, plus `WIDE`.
    cols: Vec<u32>,
    /// The wide lines, in line order.
    wide: Vec<WideLine>,
    bits: Vec<u8>,
}

impl SegIndex {
    fn new(start: u64) -> SegIndex {
        SegIndex { start, cols: Vec::new(), wide: Vec::new(), bits: Vec::new() }
    }

    /// The RAM it takes.
    fn bytes(&self) -> usize {
        self.cols.len() * 4 + self.wide.len() * size_of::<WideLine>() + self.bits.len()
    }

    /// Lines indexed so far. Only the tests ask: the passes track progress through `start` and `cols` directly.
    // TEST:history/metrics/index/tests.rs[the_index_counts_what_a_stored_line_counts, an_index_reads_up_to_what_was_asked_and_goes_on_from_there]
    #[cfg(test)]
    fn len(&self) -> usize {
        self.cols.len()
    }

    /// Read more lines from the segment's files.
    ///
    /// * `dir` - the history folder.
    /// * `want` - the seq the caller needs lines up to (exclusive).
    /// * `limit` - the seq after the last line of the segment that is on disk; never read past it.
    ///
    /// Does nothing when the index already reaches `want`. Otherwise reads at least up to `want` and, to save calls, on
    /// to the end of the chunk, but never past `limit`. An error leaves what was read so far in place.
    pub fn extend(&mut self, dir: &Path, want: u64, limit: u64) -> io::Result<()> {
        let mut at = self.start + self.cols.len() as u64;
        if at >= want {
            return Ok(());
        }
        let target = limit.min(want.max(at + CHUNK));
        while at < target {
            let hi = target.min(at + CHUNK);
            for shape in store::read_shapes(dir, self.start, at, hi)? {
                self.push(&shape);
            }
            at = hi;
        }
        Ok(())
    }

    fn push(&mut self, shape: &store::Shape) {
        let mut cols = shape.display_cols.min(WIDE - 1);
        // A flagged line whose blob is unreadable counts as narrow, the same as `Stored` lines do.
        if shape.flags & flags::HAS_WIDE != 0
            && let Some((entries, bits)) = line::wide_entries(&shape.style)
        {
            cols |= WIDE;
            self.wide.push(WideLine {
                line: self.cols.len() as u32,
                entries: entries as u32,
                at: self.bits.len() as u32,
            });
            self.bits.extend_from_slice(bits);
        }
        self.cols.push(cols);
    }

    /// Rows lines `from..to` take at a width.
    ///
    /// * `from`, `to` - positions in the segment, `to` at most `len()`.
    /// * `cols` - the width in columns.
    ///
    /// Returns the sum of their heights.
    // TEST: history/metrics/index/tests.rs[the_index_counts_what_a_stored_line_counts]
    pub fn rows(&self, from: usize, to: usize, cols: u16) -> u64 {
        // The wide line the range starts at (or the next one after it).
        let mut next = self.wide.partition_point(|w| (w.line as usize) < from);
        let mut total = 0;
        for i in from..to {
            let c = self.cols[i];
            let wide = (c & WIDE != 0).then(|| {
                let w = &self.wide[next];
                next += 1;
                let (at, entries) = (w.at as usize, w.entries as usize);
                (entries, &self.bits[at..at + entries.div_ceil(8)])
            });
            total += u64::from(height(c & !WIDE, wide, cols));
        }
        total
    }
}

/// One cached index and its size, readable without taking its lock.
#[derive(Debug)]
pub struct Slot {
    index: Mutex<SegIndex>,
    bytes: AtomicUsize,
}

impl Slot {
    /// Lock the index. One lock is one build in flight for the segment, whatever widths are asking.
    pub fn lock(&self) -> MutexGuard<'_, SegIndex> {
        self.index.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record the size after the index grew, so the cache can keep to its budget.
    pub fn grew(&self, index: &SegIndex) {
        self.bytes.store(index.bytes(), Ordering::Relaxed);
    }
}

/// The indexes of all segments of all terminals, by (history number, segment start), least recently used first out.
#[derive(Debug)]
pub struct IndexCache {
    budget: usize,
    inner: Mutex<Lru>,
}

#[derive(Debug, Default)]
struct Lru {
    /// Counts uses, so the entry with the lowest number is the least recently used.
    tick: u64,
    map: HashMap<(u64, u64), (u64, Arc<Slot>)>,
}

impl IndexCache {
    /// * `budget` - the bytes the indexes may take together. Only a lookup trims to it: indexes that grew since the
    ///   last one may go over until the next, by the one or two that were built. A build does not trim as it grows
    ///   (it would evict the index a pass of another width is about to read), so a cache nobody looks up again keeps
    ///   that surplus until its history closes.
    // TEST: history/metrics/index/tests.rs[the_cache_keeps_to_its_budget_and_drops_the_least_recently_used]
    pub fn new(budget: usize) -> Arc<IndexCache> {
        Arc::new(IndexCache { budget, inner: Mutex::new(Lru::default()) })
    }

    fn lock(&self) -> MutexGuard<'_, Lru> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The index of a segment, empty when it is not cached. Makes it the most recently used and then drops the
    /// least recently used ones until the rest fit the budget (the one returned stays).
    ///
    /// * `uid` - the history it belongs to (`Metrics::uid`), so a terminal id that is reused never finds old ones.
    /// * `seg` - `start_seq` of the segment.
    // TEST: history/metrics/index/tests.rs[the_cache_keeps_to_its_budget_and_drops_the_least_recently_used]
    pub fn get(&self, uid: u64, seg: u64) -> Arc<Slot> {
        let mut lru = self.lock();
        lru.tick += 1;
        let tick = lru.tick;
        let (used, slot) = lru.map.entry((uid, seg)).or_insert_with(|| {
            (tick, Arc::new(Slot { index: Mutex::new(SegIndex::new(seg)), bytes: AtomicUsize::new(0) }))
        });
        *used = tick;
        let slot = slot.clone();
        let mut total: usize = lru.map.values().map(|(_, s)| s.bytes.load(Ordering::Relaxed)).sum();
        while total > self.budget {
            let Some((&key, _)) = lru.map.iter().filter(|(k, _)| **k != (uid, seg)).min_by_key(|(_, (t, _))| *t) else {
                break;
            };
            let (_, gone) = lru.map.remove(&key).expect("just found");
            total -= gone.bytes.load(Ordering::Relaxed);
        }
        slot
    }

    /// Drop every index of one history (it was closed).
    pub fn forget(&self, uid: u64) {
        self.lock().map.retain(|(u, _), _| *u != uid);
    }

    /// Bytes the cached indexes take now.
    pub fn used(&self) -> usize {
        self.lock().map.values().map(|(_, s)| s.bytes.load(Ordering::Relaxed)).sum()
    }
}

#[cfg(test)]
mod tests;
