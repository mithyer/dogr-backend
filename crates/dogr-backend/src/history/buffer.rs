//! The RAM side of history: batches of encoded lines waiting for the writer thread, and the view readers get over
//! disk plus buffer.
//!
//! The extractor calls [`History::push`] from inside the core lock, so nothing here waits for the disk: a full buffer
//! drops lines before they get a `seq` instead. All disk work happens on the writer thread.

use super::ckpt::{self, Ckpt, Kind, Slot};
use super::metrics::{self, Metrics};
use super::store::{self, Store};
use super::{BATCH_BYTES, BATCH_LINES, BUFFER_CAP, DISK_BYTES, Line, MIN_SEGMENT_BYTES, SEGMENT_BYTES, Stored, flags};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The limits of one history. The defaults are the product's constants; tests shrink them.
#[derive(Clone, Debug)]
pub struct Options {
    /// A segment closes at this many `.text` + `.style` bytes.
    pub segment_bytes: u64,
    /// The most bytes one terminal's segments may hold on disk. Past it the oldest whole segments are deleted, but
    /// the newest always stays, so the limit is met to within one segment.
    pub disk_bytes: u64,
    /// Most encoded bytes the open and sealed batches may hold together.
    pub buffer_cap: usize,
    /// First wait after a failed write; doubles up to `retry_max`.
    pub retry_first: Duration,
    pub retry_max: Duration,
    /// The row-count index and passes (`metrics.rs`).
    pub metrics: metrics::Config,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            segment_bytes: SEGMENT_BYTES,
            disk_bytes: DISK_BYTES,
            buffer_cap: BUFFER_CAP,
            retry_first: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            metrics: metrics::Config::default(),
        }
    }
}

impl Options {
    /// The defaults with a terminal disk limit. Segments shrink with it (a quarter of the limit, 1 MiB at least), so
    /// a small limit is not overshot by a whole 16 MiB segment.
    ///
    /// * `disk_bytes` - the most bytes one terminal's history may take on disk.
    // TEST: history/tests.rs[a_terminal_over_its_disk_limit_loses_its_oldest_segments_and_keeps_counting]
    pub fn limited(disk_bytes: u64) -> Options {
        Options {
            segment_bytes: (disk_bytes / 4).clamp(MIN_SEGMENT_BYTES, SEGMENT_BYTES),
            disk_bytes,
            ..Options::default()
        }
    }
}

/// The file in a history folder that holds `Inner::cut`.
const CUT_FILE: &str = "cut";

/// A sealed batch: immutable, shared between the writer and readers until it is on disk.
struct Batch {
    /// The seq of `lines[0]`; the others follow without holes.
    first_seq: u64,
    lines: Vec<Line>,
    /// The writer fsyncs after writing a batch that asks for it.
    sync: bool,
}

/// What the lock protects.
struct Inner {
    /// Lines being collected; their seqs start at `open_first_seq`.
    open: Vec<Line>,
    open_first_seq: u64,
    open_bytes: usize,
    /// Sealed batches the writer has not finished, oldest first.
    sealed: VecDeque<Arc<Batch>>,
    sealed_bytes: usize,
    /// The seq the next accepted line gets.
    next_seq: u64,
    /// Every seq below this is on disk. Moves in the same lock hold that pops its batch.
    disk_next_seq: u64,
    /// `start_seq` of every segment on disk, for lock-free disk reads.
    starts: Vec<u64>,
    /// A line was dropped and no later line has carried the `GAP_BEFORE` flag yet.
    gap_pending: bool,
    /// The last write failed; the writer is retrying.
    failing: bool,
    last_push: Instant,
    /// The history is being deleted: the writer must not write.
    discard: bool,
    /// Reads show nothing below this seq: the terminal cleared its scrollback, or a new program replaced the old
    /// one. Kept in the `cut` file, so a restart does not bring the old lines back.
    cut: u64,
    /// The checkpoint the core handed over and the writer has not written yet (`ckpt.rs`).
    slot: Slot,
    /// The checkpoint file is stale and the writer must delete it before anything else.
    unlink: bool,
}

struct Shared {
    dir: PathBuf,
    opts: Options,
    inner: Mutex<Inner>,
    /// Notified when `disk_next_seq` moves or a write fails.
    progress: Condvar,
    /// `write_all` calls made by the writer.
    writes: std::sync::atomic::AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Wake-ups for the writer; what to write is read from `Inner::sealed`.
enum Msg {
    Wake,
    Stop,
    /// Delete the whole segments that start before this seq (the global limit, see `limits.rs`).
    Evict(u64),
}

/// The history of one terminal: the write buffer, the writer thread and the reader view. Dropping it flushes
/// everything buffered, with one attempt only.
// TEST: history/tests.rs[a_reader_sees_every_line_once_across_disk_and_buffer, a_failing_disk_never_blocks_and_never_leaves_a_hole_in_seq, closing_flushes_everything_and_removing_deletes_the_folder]
pub struct History {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    writer: Option<JoinHandle<()>>,
    /// Row counts at the widths viewers ask for.
    metrics: Metrics,
}

/// Where the lines on disk are, for readers that go around `History::read` (the width index).
pub struct DiskView {
    pub dir: PathBuf,
    /// `start_seq` of every segment, oldest first.
    pub starts: Vec<u64>,
    /// The seq after the last line that is on disk.
    pub end: u64,
}

impl History {
    /// Open (or continue) the history in `dir` and start its writer thread.
    ///
    /// * `dir` - the terminal's history folder, created private to the user.
    /// * `opts` - limits; `Options::default()` outside tests.
    ///
    /// Returns an error when the folder cannot be opened or holds files that are not history.
    pub fn open(dir: &Path, opts: Options) -> io::Result<History> {
        let store = Store::open(dir, &opts)?;
        let metrics = Metrics::new(opts.metrics.clone());
        let next = store.next_seq();
        let saved: u64 =
            std::fs::read_to_string(dir.join(CUT_FILE)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        // A cut can be saved while its last lines are still in RAM, and a crash then leaves a bound past the lines on
        // disk. The lines stored from here on take those seqs again, and they are new: bring the file down with the
        // bound, or the next restart would hide them.
        // TEST: history/tests.rs[stale_cut_file_after_crash_does_not_hide_new_lines_on_second_restart]
        let cut = saved.min(next);
        if cut != saved {
            save_cut(dir, cut);
        }
        let shared = Arc::new(Shared {
            dir: dir.to_path_buf(),
            opts,
            inner: Mutex::new(Inner {
                open: Vec::new(),
                open_first_seq: next,
                open_bytes: 0,
                sealed: VecDeque::new(),
                sealed_bytes: 0,
                next_seq: next,
                disk_next_seq: next,
                starts: store.starts().to_vec(),
                gap_pending: false,
                failing: false,
                last_push: Instant::now(),
                discard: false,
                cut,
                slot: Slot::default(),
                unlink: false,
            }),
            progress: Condvar::new(),
            writes: Default::default(),
        });
        let (tx, rx) = channel();
        let writer = std::thread::Builder::new().name("history-writer".into()).spawn({
            let shared = shared.clone();
            move || run_writer(&shared, store, &rx)
        })?;
        Ok(History { shared, tx, writer: Some(writer), metrics })
    }

    /// Add a finished line. Never blocks on the disk.
    ///
    /// * `line` - the encoded line; `flags::GAP_BEFORE` is added when lines were dropped before it.
    ///
    /// Returns the seq it got, or `None` when the buffer is full (or the line alone is too big): the line is dropped
    /// before it gets a seq, so seqs never have holes, and the next accepted line is flagged.
    // TEST: history/tests.rs[a_failing_disk_never_blocks_and_never_leaves_a_hole_in_seq, a_full_batch_reaches_disk_without_a_flush_call]
    pub fn push(&self, mut line: Line) -> Option<u64> {
        let size = line.text.len() + 1 + line.style.len() + store::RECORD_LEN as usize;
        let mut inner = self.shared.lock();
        let cap = self.shared.opts.buffer_cap;
        if size > cap / 2 || inner.open_bytes + inner.sealed_bytes + size > cap {
            inner.gap_pending = true;
            return None;
        }
        if std::mem::take(&mut inner.gap_pending) {
            line.flags |= flags::GAP_BEFORE;
        }
        let seq = inner.next_seq;
        inner.next_seq += 1;
        inner.open.push(line);
        inner.open_bytes += size;
        inner.last_push = Instant::now();
        if inner.open_bytes >= BATCH_BYTES || inner.open.len() >= BATCH_LINES {
            seal(&mut inner, false);
            drop(inner);
            self.tx.send(Msg::Wake).ok();
        }
        Some(seq)
    }

    /// Hand the open batch to the writer now.
    ///
    /// * `sync` - also fsync after it is written.
    pub fn flush(&self, sync: bool) {
        if seal(&mut self.shared.lock(), sync) {
            self.tx.send(Msg::Wake).ok();
        }
    }

    /// Flush with fsync when lines are waiting and nothing was pushed for `idle`.
    ///
    /// * `idle` - how long the history must have been quiet.
    ///
    /// Returns whether it flushed.
    // TEST: history/tests.rs[idle_lines_are_flushed_by_the_quiet_check_only]
    pub fn flush_if_quiet(&self, idle: Duration) -> bool {
        let mut inner = self.shared.lock();
        if inner.open.is_empty() || inner.last_push.elapsed() < idle {
            return false;
        }
        seal(&mut inner, true);
        drop(inner);
        self.tx.send(Msg::Wake).ok();
        true
    }

    /// Flush with fsync, then block until every line pushed so far is on disk.
    ///
    /// * `timeout` - the longest to wait; a failing disk would otherwise block forever.
    ///
    /// Returns false when the lines are not all on disk by then.
    pub fn wait(&self, timeout: Duration) -> bool {
        let mut inner = self.shared.lock();
        let target = inner.next_seq;
        // A backlog that was sealed before may be waiting out the retry of a failed write: wake the writer for it too,
        // the caller asked for the lines to be on disk now.
        // TEST: history/tests.rs[wait_wakes_writer_for_sealed_backlog_after_transient_error]
        let sealed = seal(&mut inner, true);
        if sealed || inner.disk_next_seq < target {
            self.tx.send(Msg::Wake).ok();
        }
        let end = Instant::now() + timeout;
        while inner.disk_next_seq < target {
            let Some(left) = end.checked_duration_since(Instant::now()) else { return false };
            inner = self.shared.progress.wait_timeout(inner, left).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
        true
    }

    /// The seq the next accepted line gets.
    pub fn next_seq(&self) -> u64 {
        self.shared.lock().next_seq
    }

    /// The seq after the last line that is on disk.
    pub fn on_disk(&self) -> u64 {
        self.shared.lock().disk_next_seq
    }

    /// The row counts of this history.
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Where the segments are and how far they go.
    pub fn disk_view(&self) -> DiskView {
        let inner = self.shared.lock();
        DiskView { dir: self.shared.dir.clone(), starts: inner.starts.clone(), end: inner.disk_next_seq }
    }

    /// Whether the history is being deleted.
    pub fn discarded(&self) -> bool {
        self.shared.lock().discard
    }

    /// The oldest seq that can be read.
    pub fn first_seq(&self) -> u64 {
        let inner = self.shared.lock();
        inner.starts.first().copied().unwrap_or(inner.disk_next_seq)
    }

    /// The oldest seq a read of the terminal's text starts at: the stored lines before it stay on disk, but are
    /// not part of what the terminal shows (see `cut`).
    pub fn visible_from(&self) -> u64 {
        let inner = self.shared.lock();
        inner.starts.first().copied().unwrap_or(inner.disk_next_seq).max(inner.cut)
    }

    /// Hide every line stored so far from reads of the terminal's text. The lines stay on disk. The new bound is
    /// written to the `cut` file before this returns (a few bytes, and a cut is rare), so it survives a restart.
    // TEST: history/tests.rs[a_cut_survives_a_reopen]
    pub fn cut(&self) {
        let mut inner = self.shared.lock();
        if inner.discard {
            return;
        }
        inner.cut = inner.next_seq;
        save_cut(&self.shared.dir, inner.cut);
    }

    /// Hand a checkpoint of the screen to the writer, without waiting for the disk. The lines exported so far are
    /// sealed and counted in the checkpoint, and the writer writes it once they are on disk (an epoch checkpoint
    /// even holds back the lines after it, a resize one waits for the resizing to stop). Only the newest waiting
    /// checkpoint is kept.
    ///
    /// * `ckpt` - the screen payload and where it sits; its `committed_next_seq` is set here.
    /// * `kind` - why it was taken, which decides when it is written.
    // TEST: history/ckpt/tests.rs[a_checkpoint_is_written_after_the_lines_it_counts, an_epoch_checkpoint_is_on_disk_before_the_first_line_of_its_epoch, a_resize_drag_writes_one_checkpoint_after_it_stops]
    pub fn checkpoint(&self, mut ckpt: Ckpt, kind: Kind) {
        let mut inner = self.shared.lock();
        if inner.discard {
            return;
        }
        // The checkpoint says every line below `next_seq` is exported: they must all reach the writer. A resize one
        // is not written before its time, so its lines go when it is due (the writer seals them then): sealing at
        // every frame of a drag would write and fsync the lines each time.
        // TEST: history/tap/tests.rs[resize_drag_within_resize_delay_does_not_flush_each_frame]
        if kind != Kind::Resize {
            seal(&mut inner, true);
        }
        ckpt.committed_next_seq = inner.next_seq;
        inner.slot.offer(ckpt, kind, Instant::now());
        drop(inner);
        self.tx.send(Msg::Wake).ok();
    }

    /// The terminal's screen no longer matches the stored checkpoint (the terminal ended or starts over): drop the
    /// waiting one and have the writer delete the file.
    // TEST: history/ckpt/tests.rs[resetting_removes_the_file_and_drops_a_waiting_checkpoint]
    pub fn reset_checkpoint(&self) {
        let mut inner = self.shared.lock();
        inner.slot.clear();
        inner.unlink = true;
        drop(inner);
        self.tx.send(Msg::Wake).ok();
    }

    /// False while the disk is failing or lines were dropped and not yet marked by a later line.
    pub fn healthy(&self) -> bool {
        let inner = self.shared.lock();
        !inner.failing && !inner.gap_pending
    }

    /// `write_all` calls the writer has made (tests check a burst costs a few).
    pub fn writes(&self) -> u64 {
        self.shared.writes.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Read lines from the unified view: segments on disk, then the buffer. Holds the lock only to copy the buffered
    /// part; the disk part is read without it, so call this off the async runtime.
    ///
    /// * `from` - the first seq wanted.
    /// * `count` - at most this many lines.
    ///
    /// Returns the lines in seq order, fewer when the history ends or starts inside the range.
    // TEST: history/tests.rs[a_reader_sees_every_line_once_across_disk_and_buffer]
    pub fn read(&self, from: u64, count: usize) -> io::Result<Vec<Stored>> {
        let (starts, disk_end, to, buffered) = {
            let inner = self.shared.lock();
            let to = from.saturating_add(count as u64).min(inner.next_seq);
            let mut buffered = Vec::new();
            // Everything below `disk_next_seq` is read from disk, everything above comes from here, so a line
            // is returned once even while the writer is mid-batch.
            let mut take = |first_seq: u64, lines: &[Line]| {
                for (i, l) in lines.iter().enumerate() {
                    let seq = first_seq + i as u64;
                    if seq >= from.max(inner.disk_next_seq) && seq < to {
                        buffered.push(Stored {
                            seq,
                            flags: l.flags,
                            display_cols: l.display_cols,
                            text: String::from_utf8_lossy(&l.text).into_owned(),
                            style: l.style.clone(),
                        });
                    }
                }
            };
            for b in &inner.sealed {
                take(b.first_seq, &b.lines);
            }
            take(inner.open_first_seq, &inner.open);
            (inner.starts.clone(), inner.disk_next_seq, to, buffered)
        };
        let mut out = store::read_disk(&self.shared.dir, &starts, disk_end, from, to.min(disk_end))?;
        out.extend(buffered);
        Ok(out)
    }

    /// Ask the writer to delete the whole segments that start before `seq`, without waiting. The newest segment
    /// stays. Used by the global limit; the per-terminal one is applied by the writer itself.
    ///
    /// * `seq` - the first seq to keep, as far as whole segments allow.
    // TEST: history/limits.rs[tests::a_pass_trims_open_and_closed_histories]
    pub fn evict_before(&self, seq: u64) {
        self.tx.send(Msg::Evict(seq)).ok();
    }

    /// Delete the history without waiting: the buffer is dropped and the writer thread removes the folder when it
    /// wakes (`terminal.rm`, called with the core lock held). Reads stay possible until the folder is gone.
    // TEST: history/tests.rs[discarding_returns_at_once_and_the_writer_deletes_the_folder]
    pub fn discard(&self) {
        self.shared.lock().discard = true;
        self.metrics.close();
        self.tx.send(Msg::Stop).ok();
    }

    /// Delete the history and wait until it is gone: the buffer is discarded and the folder removed.
    pub fn remove(mut self) {
        self.shared.lock().discard = true;
        self.metrics.close();
        self.stop();
        std::fs::remove_dir_all(&self.shared.dir).ok();
    }

    /// Stop the writer after one last attempt to write what is sealed, and wait for it.
    fn stop(&mut self) {
        if let Some(writer) = self.writer.take() {
            self.tx.send(Msg::Stop).ok();
            writer.join().ok();
        }
    }
}

impl Drop for History {
    fn drop(&mut self) {
        self.metrics.close();
        if self.writer.is_some() {
            seal(&mut self.shared.lock(), true);
            self.stop();
        }
    }
}

/// Write the cut bound of a history folder (a few bytes, replaced whole so a crash leaves the old or the new one).
///
/// * `dir` - the history folder.
/// * `cut` - the oldest seq that reads of the terminal's text start at.
// TEST: history/tests.rs[a_cut_survives_a_reopen]
fn save_cut(dir: &Path, cut: u64) {
    let (tmp, file) = (dir.join("cut.tmp"), dir.join(CUT_FILE));
    if let Err(e) = std::fs::write(&tmp, cut.to_string()).and_then(|()| std::fs::rename(&tmp, &file)) {
        // Better to show the old lines again after a restart than to fail the terminal.
        let _ = writeln!(io::stderr(), "core: history cut not saved in {}: {e}", dir.display());
    }
}

/// Turn the open batch into a sealed one. Returns whether there was anything to seal.
fn seal(inner: &mut Inner, sync: bool) -> bool {
    if inner.open.is_empty() {
        return false;
    }
    let lines = std::mem::take(&mut inner.open);
    let batch = Batch { first_seq: inner.open_first_seq, lines, sync };
    inner.sealed_bytes += std::mem::take(&mut inner.open_bytes);
    inner.open_first_seq = inner.next_seq;
    inner.sealed.push_back(Arc::new(batch));
    true
}

/// The writer thread: writes sealed batches in order, merging a backlog into one call, then the checkpoint when it is
/// due, and retries a failure with a doubling wait.
fn run_writer(shared: &Shared, mut store: Store, rx: &Receiver<Msg>) {
    let mut delay = shared.opts.retry_first;
    // A checkpoint was just written: the lines it held back may be written now, so go round without waiting.
    let mut again = false;
    // Stop was asked: finish what is held back by a checkpoint, then leave. Kept across rounds because a round that
    // wrote a checkpoint goes on (`again`) with a plain wake-up message, not the stop one.
    // TEST: history/tests.rs[drop_with_pending_epoch_checkpoint_still_flushes_buffered_lines]
    let mut stopping = false;
    loop {
        let (failing, deadline) = {
            let inner = shared.lock();
            (inner.failing, inner.slot.deadline())
        };
        let msg = if std::mem::take(&mut again) {
            Ok(Msg::Wake)
        } else {
            // Wait for a message, but no longer than the next retry of a failed write or a checkpoint's time.
            let until_deadline = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            match [failing.then_some(delay), until_deadline].into_iter().flatten().min() {
                Some(wait) => rx.recv_timeout(wait),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            }
        };
        stopping |= matches!(msg, Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected));
        // The sealed deque, not the message, says what is left to write.
        let (batches, gate, unlink) = {
            let mut inner = shared.lock();
            if inner.discard {
                drop(inner);
                std::fs::remove_dir_all(&shared.dir).ok();
                return;
            }
            // A resize checkpoint whose time came counts lines that may still be in the open batch (`checkpoint` does
            // not hand them over while a drag goes on): they must be on disk before it is written.
            if inner.slot.deadline().is_some_and(|d| Instant::now() >= d) {
                seal(&mut inner, true);
            }
            let batches: Vec<Arc<Batch>> = inner.sealed.iter().cloned().collect();
            (batches, inner.slot.gate(), std::mem::take(&mut inner.unlink))
        };
        if unlink {
            ckpt::remove(&shared.dir);
        }
        if let Ok(Msg::Evict(seq)) = msg {
            report(&shared.dir, store.evict_before(seq));
            shared.lock().starts = store.starts().to_vec();
        }
        let mut lines_ok = None;
        if !batches.is_empty() {
            let result = write_batches(&mut store, &batches, gate, shared.opts.disk_bytes, &shared.dir);
            shared.writes.store(store.writes, std::sync::atomic::Ordering::Relaxed);
            let mut inner = shared.lock();
            // Pop the batches that are wholly on disk; a half-written one stays and is resumed.
            while let Some(front) = inner.sealed.front() {
                if front.first_seq + front.lines.len() as u64 > store.next_seq() {
                    break;
                }
                let done = inner.sealed.pop_front().expect("front");
                inner.sealed_bytes -= done.lines.iter().map(encoded_size).sum::<usize>();
            }
            inner.disk_next_seq = store.next_seq();
            inner.starts = store.starts().to_vec();
            inner.failing = result.is_err();
            shared.progress.notify_all();
            lines_ok = Some(result.is_ok());
        }
        // The checkpoint goes after the lines it counts, which must be durable before it says they exist. It is
        // copied out of the slot and only released once written, so a failed write is tried again.
        let due = shared.lock().slot.due(Instant::now(), store.next_seq());
        let mut ckpt_ok = None;
        if let Some((generation, ckpt)) = due {
            let result = store.sync().and_then(|()| ckpt::write(&shared.dir, &ckpt));
            if result.is_ok() {
                shared.lock().slot.done(generation);
                again = true;
            }
            ckpt_ok = Some(result.is_ok());
        }
        if lines_ok.is_some() || ckpt_ok.is_some() {
            let ok = lines_ok.unwrap_or(true) && ckpt_ok.unwrap_or(true);
            let mut inner = shared.lock();
            inner.failing = !ok;
            delay = if ok { shared.opts.retry_first } else { (delay * 2).min(shared.opts.retry_max) };
            shared.progress.notify_all();
        }
        if stopping && !again {
            return;
        }
    }
}

fn encoded_size(line: &Line) -> usize {
    line.text.len() + 1 + line.style.len() + store::RECORD_LEN as usize
}

/// Say on stderr that old segments could not be deleted. That is not a failed write: nothing is lost, the folder is
/// only bigger than allowed until the next try.
fn report(dir: &Path, result: io::Result<()>) {
    if let Err(e) = result {
        let _ = writeln!(io::stderr(), "core: history not trimmed in {}: {e}", dir.display());
    }
}

/// Append the batches to the store, skipping lines an earlier, half-failed attempt already wrote, then delete the
/// oldest segments past the terminal's limit.
///
/// * `gate` - write no line at or after this seq (an epoch checkpoint comes first).
/// * `disk_bytes` - the terminal's disk limit.
/// * `dir` - the history folder, for the message when deleting fails.
fn write_batches(
    store: &mut Store,
    batches: &[Arc<Batch>],
    gate: Option<u64>,
    disk_bytes: u64,
    dir: &Path,
) -> io::Result<()> {
    let have = store.next_seq();
    let end = gate.unwrap_or(u64::MAX);
    let lines: Vec<&Line> = batches
        .iter()
        .flat_map(|b| b.lines.iter().enumerate().map(|(i, l)| (b.first_seq + i as u64, l)))
        .filter(|(seq, _)| (have..end).contains(seq))
        .map(|(_, l)| l)
        .collect();
    store.append(&lines)?;
    if batches.iter().any(|b| b.sync) {
        store.sync()?;
    }
    report(dir, store.evict_over(disk_bytes));
    Ok(())
}
