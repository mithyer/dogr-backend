//! The pass: a thread that counts the rows of one width, a block of lines at a time, until it has caught up.
//!
//! It owns no lines and no files. Every block is counted from the segment indexes (for lines on disk) or from the
//! lines themselves (for those still in the write buffer), and the total of each block is put in the width's cell as
//! soon as it is known, so a viewer that stopped waiting loses nothing and the next ask goes on from there.

use super::index::IndexCache;
use super::{BLOCK, Cell, Config, stored_height};
use crate::history::History;
use std::io;
use std::sync::Weak;

/// Why a block could not be counted.
enum Failure {
    /// Some of its lines were evicted (or are before the first segment): count from the next block on.
    Gone,
    /// The disk failed.
    Io,
}

/// Count rows until the width has caught up with the history, is asked to stop, or nobody has asked for a while.
///
/// * `history` - the history to count. Held only while a block is counted, so a closed terminal is not kept alive.
/// * `cell` - the width's counts, which this thread has been marked as running in.
/// * `cfg` - the idle time and pause.
/// * `uid` - which history's indexes to use.
// TEST: history/metrics/tests.rs[a_slow_pass_answers_building_with_its_progress_and_goes_on, a_dragged_window_leaves_at_most_four_passes_and_none_once_nobody_asks]
pub(super) fn run(history: &Weak<History>, cell: &Cell, cfg: &Config, uid: u64) {
    loop {
        let Some(h) = history.upgrade() else { return stop(cell, cfg, uid) };
        let (block, cols) = {
            let mut w = cell.lock();
            w.rebase(h.visible_from());
            if w.cancel || w.asked.elapsed() > cfg.idle || h.discarded() || !w.behind(h.next_seq()) {
                drop(w);
                return stop(cell, cfg, uid);
            }
            (w.first + w.cum.len() as u64, w.cols)
        };
        let counted = count_block(&h, &cfg.cache, uid, cols, block);
        drop(h);
        let mut w = cell.lock();
        match counted {
            // The width may have moved on (rebased past this block, or skipped) while it was being counted.
            Ok(rows) if w.first + w.cum.len() as u64 == block => w.push(rows),
            Ok(_) => {}
            Err(Failure::Gone) => w.skip(block),
            Err(Failure::Io) => {
                w.failed = true;
                drop(w);
                return stop(cell, cfg, uid);
            }
        }
        drop(w);
        cell.moved.notify_all();
        if !cfg.pause.is_zero() {
            std::thread::sleep(cfg.pause);
        }
    }
}

/// Mark the pass as ended and wake whoever waits for it.
///
/// A pass that ends because its history was closed drops the indexes it may have made after the close.
fn stop(cell: &Cell, cfg: &Config, uid: u64) {
    let mut w = cell.lock();
    w.running = false;
    if w.closed {
        cfg.cache.forget(uid);
    }
    drop(w);
    cell.moved.notify_all();
}

/// The rows of the lines of one block.
///
/// * `h` - the history.
/// * `cache` - the segment indexes.
/// * `uid` - which history's indexes to use.
/// * `cols` - the width in columns.
/// * `block` - the block number: lines `block * BLOCK` up to the next block.
fn count_block(h: &History, cache: &IndexCache, uid: u64, cols: u16, block: u64) -> Result<u64, Failure> {
    let (lo, hi) = (block * BLOCK, (block + 1) * BLOCK);
    let disk = h.disk_view();
    let on_disk = hi.min(disk.end);
    let (mut at, mut rows) = (lo, 0);
    // The part on disk comes from the indexes, one segment at a time.
    for (i, &seg) in disk.starts.iter().enumerate() {
        let seg_end = disk.starts.get(i + 1).copied().unwrap_or(disk.end);
        let (from, to) = (at.max(seg), on_disk.min(seg_end));
        if from >= to {
            continue;
        }
        if from > at {
            return Err(Failure::Gone);
        }
        let slot = cache.get(uid, seg);
        let mut index = slot.lock();
        let built = index.extend(&disk.dir, to, seg_end);
        slot.grew(&index);
        match built {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Failure::Gone),
            Err(_) => return Err(Failure::Io),
            Ok(()) => {}
        }
        rows += index.rows((from - seg) as usize, (to - seg) as usize, cols);
        at = to;
    }
    if at < on_disk {
        return Err(Failure::Gone);
    }
    // What the writer has not put on disk yet is counted from the lines themselves.
    if at < hi {
        let lines = h.read(at, (hi - at) as usize).map_err(|_| Failure::Io)?;
        if lines.len() as u64 != hi - at || lines[0].seq != at {
            return Err(Failure::Gone);
        }
        rows += lines.iter().map(|l| u64::from(stored_height(l, cols))).sum::<u64>();
    }
    Ok(rows)
}
