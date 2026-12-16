use super::*;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A scratch directory under the tests' temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        Scratch(crate::test_tmp().join(format!("dgrn-history-{}", crate::platform::random_hex())))
    }
    /// The terminal's history folder inside the scratch directory.
    fn dir(&self) -> PathBuf {
        self.0.join("history").join("t1")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn line(text: &str) -> Line {
    Line { text: text.into(), style: b"S".to_vec(), display_cols: text.chars().count() as u32, flags: 0 }
}

fn flagged(text: &str, flags: u16) -> Line {
    Line { flags, ..line(text) }
}

/// Fast retries so the failure tests do not wait seconds.
fn quick() -> Options {
    Options { retry_first: Duration::from_millis(10), retry_max: Duration::from_millis(40), ..Options::default() }
}

fn texts(lines: &[Stored]) -> Vec<&str> {
    lines.iter().map(|l| l.text.as_str()).collect()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn segment_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[test]
fn lines_survive_a_reopen_and_the_text_file_is_plain_lines() {
    let scratch = Scratch::new();
    let mut store = Store::open(&scratch.dir(), &Options::default()).unwrap();
    store.append(&[&line("alpha"), &flagged("世界", flags::HAS_WIDE | flags::ALT_EXIT)]).unwrap();
    assert_eq!(store.next_seq(), 2);
    drop(store);
    let store = Store::open(&scratch.dir(), &Options::default()).unwrap();
    assert_eq!(store.next_seq(), 2);
    let got = store::read_disk(&scratch.dir(), store.starts(), 2, 0, 2).unwrap();
    assert_eq!(texts(&got), ["alpha", "世界"]);
    assert_eq!((got[1].seq, got[1].display_cols, got[1].flags), (1, 2, flags::HAS_WIDE | flags::ALT_EXIT));
    let text = std::fs::read(scratch.dir().join("seg_0.text")).unwrap();
    assert_eq!(&text[store::HEADER_LEN as usize..], "alpha\n世界\n".as_bytes());
}

#[test]
fn segments_rotate_and_reads_cross_them() {
    let scratch = Scratch::new();
    let opts = Options { segment_bytes: 100, ..Options::default() };
    let mut store = Store::open(&scratch.dir(), &opts).unwrap();
    let all: Vec<Line> = (0..30).map(|i| line(&format!("line number {i:02}"))).collect();
    store.append(&all.iter().collect::<Vec<_>>()).unwrap();
    assert!(store.starts().len() > 3, "{:?}", store.starts());
    let names = segment_files(&scratch.dir());
    assert!(names.contains(&"seg_0.idx".to_string()) && names.len() == store.starts().len() * 3, "{names:?}");
    let got = store::read_disk(&scratch.dir(), store.starts(), 30, 0, 30).unwrap();
    assert_eq!(got.iter().map(|l| l.seq).collect::<Vec<_>>(), (0..30).collect::<Vec<_>>());
    assert_eq!(got[17].text, "line number 17");
    let middle = store::read_disk(&scratch.dir(), store.starts(), 30, 9, 14).unwrap();
    assert_eq!(texts(&middle), (9..14).map(|i| format!("line number {i:02}")).collect::<Vec<_>>());
}

#[test]
fn a_torn_tail_is_cut_back_to_the_last_complete_line() {
    use std::io::Write;
    let scratch = Scratch::new();
    let mut store = Store::open(&scratch.dir(), &Options::default()).unwrap();
    store.append(&[&line("one"), &line("two"), &line("three")]).unwrap();
    drop(store);
    let text_len = std::fs::metadata(scratch.dir().join("seg_0.text")).unwrap().len();
    let style_len = std::fs::metadata(scratch.dir().join("seg_0.style")).unwrap().len();
    let append = |name: &str, bytes: &[u8]| {
        let mut file = std::fs::OpenOptions::new().append(true).open(scratch.dir().join(name)).unwrap();
        file.write_all(bytes).unwrap();
    };
    // Text and style of a line whose index record never landed, a whole record that points past the data, and a half record.
    append("seg_0.text", b"never indexed\n");
    append("seg_0.style", b"S");
    let mut bad = vec![0u8; store::RECORD_LEN as usize];
    bad[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
    bad[4..8].copy_from_slice(&5u32.to_le_bytes());
    append("seg_0.idx", &bad);
    append("seg_0.idx", &[7; 10]);
    let mut store = Store::open(&scratch.dir(), &Options::default()).unwrap();
    assert_eq!(store.next_seq(), 3);
    assert_eq!(std::fs::metadata(scratch.dir().join("seg_0.text")).unwrap().len(), text_len);
    assert_eq!(std::fs::metadata(scratch.dir().join("seg_0.style")).unwrap().len(), style_len);
    store.append(&[&line("four")]).unwrap();
    assert_eq!(store.starts(), [0, 3]);
    let got = store::read_disk(&scratch.dir(), store.starts(), 4, 0, 4).unwrap();
    assert_eq!(texts(&got), ["one", "two", "three", "four"]);
}

#[test]
fn a_segment_without_lines_is_dropped_when_reopened() {
    let scratch = Scratch::new();
    let mut store = Store::open(&scratch.dir(), &Options::default()).unwrap();
    store.append(&[&line("kept")]).unwrap();
    drop(store);
    std::fs::write(scratch.dir().join("seg_1.text"), b"torn creation").unwrap();
    let store = Store::open(&scratch.dir(), &Options::default()).unwrap();
    assert_eq!((store.next_seq(), store.starts().to_vec()), (1, vec![0]));
    assert_eq!(segment_files(&scratch.dir()), ["seg_0.idx", "seg_0.style", "seg_0.text"]);
}

#[cfg(unix)]
#[test]
fn history_is_private_to_the_user() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let mut store = Store::open(&scratch.dir(), &Options::default()).unwrap();
    store.append(&[&line("secret")]).unwrap();
    let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(scratch.dir()), 0o700);
    for name in ["seg_0.idx", "seg_0.text", "seg_0.style"] {
        assert_eq!(mode(scratch.dir().join(name)), 0o600, "{name}");
    }
}

#[test]
fn a_reader_sees_every_line_once_across_disk_and_buffer() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    for i in 0..10 {
        assert_eq!(history.push(line(&format!("on disk {i}"))), Some(i));
    }
    assert!(history.wait(Duration::from_secs(5)));
    assert_eq!(history.on_disk(), 10);
    for i in 10..15 {
        history.push(line(&format!("in memory {i}")));
    }
    assert_eq!((history.next_seq(), history.on_disk()), (15, 10), "the open batch is not flushed by itself");
    let got = history.read(0, 100).unwrap();
    assert_eq!(got.iter().map(|l| l.seq).collect::<Vec<_>>(), (0..15).collect::<Vec<_>>());
    assert_eq!((got[9].text.as_str(), got[10].text.as_str()), ("on disk 9", "in memory 10"));
    assert_eq!(texts(&history.read(8, 4).unwrap()), ["on disk 8", "on disk 9", "in memory 10", "in memory 11"]);
    assert!(history.read(15, 5).unwrap().is_empty());
}

#[test]
fn a_read_carries_each_lines_style_bytes_from_disk_and_from_the_buffer() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    let styled = |text: &str, style: &[u8]| Line { style: style.to_vec(), ..line(text) };
    history.push(styled("plain", b""));
    history.push(styled("red", b"R1"));
    assert!(history.wait(Duration::from_secs(5)));
    history.push(styled("blue", b"B22"));
    history.push(styled("plain again", b""));
    let got = history.read(0, 10).unwrap();
    let styles: Vec<&[u8]> = got.iter().map(|l| l.style.as_slice()).collect();
    assert_eq!(styles, [&b""[..], b"R1", b"B22", b""], "lines 0-1 come from disk, 2-3 from memory");
}

#[test]
fn a_full_batch_reaches_disk_without_a_flush_call() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    for i in 0..(BATCH_LINES + 10) {
        history.push(line(&i.to_string()));
    }
    until("the full batch on disk", || history.on_disk() >= BATCH_LINES as u64);
    assert_eq!(history.next_seq(), (BATCH_LINES + 10) as u64);
}

#[test]
fn a_burst_costs_one_write_per_file_per_full_batch() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    let body = "x".repeat(100);
    let lines = 20_000;
    for _ in 0..lines {
        history.push(line(&body));
    }
    assert!(history.wait(Duration::from_secs(10)));
    let batches = lines * (body.len() + 1 + 1 + store::RECORD_LEN as usize) / BATCH_BYTES + 2;
    // Three files per batch, plus the three header writes of the one segment.
    assert!(history.writes() <= 3 * batches as u64 + 3, "{} writes for {batches} batches", history.writes());
    assert_eq!(history.read(19_990, 100).unwrap().len(), 10);
}

#[test]
fn idle_lines_are_flushed_by_the_quiet_check_only() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    history.push(line("a"));
    history.push(line("b"));
    assert!(!history.flush_if_quiet(Duration::from_secs(3600)));
    assert_eq!(history.on_disk(), 0);
    assert!(history.flush_if_quiet(Duration::ZERO));
    until("the quiet flush", || history.on_disk() == 2);
    assert!(!history.flush_if_quiet(Duration::ZERO), "nothing left to flush");
}

#[test]
fn a_failing_disk_never_blocks_and_never_leaves_a_hole_in_seq() {
    let scratch = Scratch::new();
    let opts = Options { buffer_cap: 4096, ..quick() };
    let history = History::open(&scratch.dir(), opts).unwrap();
    // A file where the folder was: creating the first segment fails until it is put right.
    std::fs::remove_dir_all(scratch.dir()).unwrap();
    std::fs::write(scratch.dir(), b"in the way").unwrap();
    let mut accepted = Vec::new();
    let mut dropped = 0;
    for i in 0..200 {
        match history.push(line(&format!("line {i:03} {}", "x".repeat(40)))) {
            Some(seq) => accepted.push(seq),
            None => dropped += 1,
        }
        if i % 20 == 0 {
            history.flush(false);
        }
    }
    assert!(dropped > 100 && !accepted.is_empty(), "{} accepted, {dropped} dropped", accepted.len());
    assert_eq!(accepted, (0..accepted.len() as u64).collect::<Vec<_>>(), "dropped lines get no seq");
    assert!(!history.healthy());
    assert!(!history.wait(Duration::from_millis(100)), "a broken disk is reported, not waited on forever");
    std::fs::remove_file(scratch.dir()).unwrap();
    until("the buffer to reach the repaired disk", || history.on_disk() == accepted.len() as u64);
    assert!(!history.healthy(), "the gap is still pending until a line follows it");
    let next = history.push(line("after the gap")).unwrap();
    assert!(history.wait(Duration::from_secs(5)));
    assert!(history.healthy());
    let got = history.read(0, 1000).unwrap();
    assert_eq!(got.len() as u64, next + 1);
    let flagged: Vec<u64> = got.iter().filter(|l| l.flags & flags::GAP_BEFORE != 0).map(|l| l.seq).collect();
    assert_eq!(flagged, [next], "only the line after the drops carries the gap");
}

#[test]
fn closing_flushes_everything_and_removing_deletes_the_folder() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    for i in 0..7 {
        history.push(line(&format!("l{i}")));
    }
    drop(history);
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    assert_eq!((history.next_seq(), history.on_disk()), (7, 7));
    assert_eq!(texts(&history.read(5, 10).unwrap()), ["l5", "l6"]);
    history.push(line("never written"));
    history.remove();
    assert!(!scratch.dir().exists());
}

#[test]
fn discarding_returns_at_once_and_the_writer_deletes_the_folder() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    history.push(line("a"));
    assert!(history.wait(Duration::from_secs(5)));
    assert!(scratch.dir().exists());
    history.push(line("never written"));
    history.discard();
    let end = Instant::now() + Duration::from_secs(5);
    while scratch.dir().exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!scratch.dir().exists());
    drop(history); // joins the finished writer
}

#[test]
fn a_cut_survives_a_reopen() {
    let scratch = Scratch::new();
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    for i in 0..3 {
        history.push(line(&format!("old{i}")));
    }
    assert_eq!(history.visible_from(), 0);
    history.cut();
    history.push(line("new"));
    assert_eq!(history.visible_from(), 3);
    drop(history);
    let history = History::open(&scratch.dir(), Options::default()).unwrap();
    assert_eq!(history.visible_from(), 3, "the bound is kept");
    assert_eq!(texts(&history.read(0, 10).unwrap()), ["old0", "old1", "old2", "new"], "the lines stay stored");
}

/// Bytes all files in a history folder take.
fn folder_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().metadata().unwrap().len()).sum()
}

#[test]
fn a_terminal_over_its_disk_limit_loses_its_oldest_segments_and_keeps_counting() {
    let scratch = Scratch::new();
    // Five lines fill a segment (248 bytes), so 600 bytes keep two whole segments.
    let opts = Options { segment_bytes: 100, disk_bytes: 600, ..quick() };
    let history = History::open(&scratch.dir(), opts.clone()).unwrap();
    for i in 0..60 {
        history.push(line(&format!("line number {i:02}")));
    }
    assert!(history.wait(Duration::from_secs(5)));
    let first = history.first_seq();
    assert!(first > 0 && first.is_multiple_of(5), "whole segments only, the oldest first: {first}");
    assert!(folder_bytes(&scratch.dir()) <= 600, "{} bytes left", folder_bytes(&scratch.dir()));
    assert_eq!(history.visible_from(), first);
    let kept = history.read(0, 100).unwrap();
    assert_eq!(kept.iter().map(|l| l.seq).collect::<Vec<_>>(), (first..60).collect::<Vec<_>>());
    assert_eq!(kept.last().unwrap().text, "line number 59");
    // A seq is never reused.
    assert_eq!(history.push(line("after")), Some(60));
    drop(history);
    let reopened = Store::open(&scratch.dir(), &opts).unwrap();
    assert_eq!(reopened.next_seq(), 61, "the count survives a reopen");
    // However small the limit, the newest segment stays.
    let mut store = reopened;
    store.evict_over(0).unwrap();
    assert_eq!(store.starts().len(), 1);
    assert_eq!(store.next_seq(), 61);
}

#[test]
fn a_reader_skips_a_segment_evicted_under_it() {
    let scratch = Scratch::new();
    let opts = Options { segment_bytes: 100, ..Options::default() };
    let mut store = Store::open(&scratch.dir(), &opts).unwrap();
    let all: Vec<Line> = (0..20).map(|i| line(&format!("line number {i:02}"))).collect();
    store.append(&all.iter().collect::<Vec<_>>()).unwrap();
    // The reader listed the segments, then the oldest was evicted.
    let listed = store.starts().to_vec();
    store.evict_before(5).unwrap();
    assert_eq!(store.starts()[0], 5);
    let got = store::read_disk(&scratch.dir(), &listed, 20, 0, 20).unwrap();
    assert_eq!(got.iter().map(|l| l.seq).collect::<Vec<_>>(), (5..20).collect::<Vec<_>>());
}

#[test]
fn a_segment_half_deleted_by_a_crash_is_finished_on_reopen() {
    let scratch = Scratch::new();
    let opts = Options { segment_bytes: 100, ..Options::default() };
    let mut store = Store::open(&scratch.dir(), &opts).unwrap();
    let all: Vec<Line> = (0..20).map(|i| line(&format!("line number {i:02}"))).collect();
    store.append(&all.iter().collect::<Vec<_>>()).unwrap();
    drop(store);
    // Eviction deletes `.idx` first; the crash came right after it.
    std::fs::remove_file(scratch.dir().join("seg_0.idx")).unwrap();
    let store = Store::open(&scratch.dir(), &opts).unwrap();
    assert_eq!(store.starts()[0], 5);
    assert_eq!(store.next_seq(), 20);
    assert!(!segment_files(&scratch.dir()).iter().any(|n| n.starts_with("seg_0.")));
}

/// Twenty lines in segments that start at 0, 5, 10 and 15.
fn twenty_lines(scratch: &Scratch, opts: &Options) {
    let mut store = Store::open(&scratch.dir(), opts).unwrap();
    let all: Vec<Line> = (0..20).map(|i| line(&format!("line number {i:02}"))).collect();
    store.append(&all.iter().collect::<Vec<_>>()).unwrap();
}

#[test]
fn a_folder_is_cut_back_to_a_seq_and_counts_on_from_there() {
    let scratch = Scratch::new();
    let opts = Options { segment_bytes: 100, ..Options::default() };
    twenty_lines(&scratch, &opts);
    // Inside a segment: the later segments go, the one holding the seq keeps its first two lines.
    store::cut_dir_to(&scratch.dir(), 12).unwrap();
    let mut store = Store::open(&scratch.dir(), &opts).unwrap();
    assert_eq!((store.starts(), store.next_seq()), (&[0, 5, 10][..], 12));
    store.append(&[&line("again")]).unwrap();
    let got = store::read_disk(&scratch.dir(), store.starts(), 13, 8, 13).unwrap();
    assert_eq!(texts(&got), ["line number 08", "line number 09", "line number 10", "line number 11", "again"]);
    drop(store);
    // Cutting twice, or past the end, changes nothing.
    store::cut_dir_to(&scratch.dir(), 13).unwrap();
    store::cut_dir_to(&scratch.dir(), 99).unwrap();
    assert_eq!(Store::open(&scratch.dir(), &opts).unwrap().next_seq(), 13);
    // On the first seq of a segment.
    store::cut_dir_to(&scratch.dir(), 10).unwrap();
    let store = Store::open(&scratch.dir(), &opts).unwrap();
    assert_eq!((store.starts(), store.next_seq()), (&[0, 5][..], 10));
}

#[test]
fn a_cut_to_the_first_seq_of_the_only_segment_left_keeps_the_count() {
    let scratch = Scratch::new();
    let opts = Options { segment_bytes: 100, ..Options::default() };
    twenty_lines(&scratch, &opts);
    let mut store = Store::open(&scratch.dir(), &opts).unwrap();
    store.evict_before(15).unwrap();
    drop(store);
    assert_eq!(segment_files(&scratch.dir()).len(), 3);
    store::cut_dir_to(&scratch.dir(), 15).unwrap();
    // No lines are left, but a new one is still seq 15 and not 0 again.
    let mut store = Store::open(&scratch.dir(), &opts).unwrap();
    assert_eq!(store.next_seq(), 15);
    store.append(&[&line("after")]).unwrap();
    assert_eq!(store.starts(), [15]);
    // Below every segment there is nothing to cut back to: the folder stays as it is.
    drop(store);
    store::cut_dir_to(&scratch.dir(), 3).unwrap();
    assert_eq!(Store::open(&scratch.dir(), &opts).unwrap().next_seq(), 16);
}

/// Audit #3: when `History::drop` sends `Msg::Stop` while an `Epoch` checkpoint gate is active (for instance after
/// a transient disk error recovers), the writer writes the checkpoint and sets `again = true`, yet exits at
/// `if stop { return; }` without flushing the gated lines buffered behind it.
#[cfg(unix)]
#[test]
fn drop_with_pending_epoch_checkpoint_still_flushes_buffered_lines() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let dir = scratch.dir();
    let opts =
        Options { retry_first: Duration::from_secs(10), retry_max: Duration::from_secs(30), ..Options::default() };
    let epoch = ckpt::Ckpt {
        cols: 80,
        rows: 24,
        committed_next_seq: 0,
        holder_raw_offset: 0,
        pending_rows: 0,
        ref_row: 0,
        alt_screen: false,
        alt_painted: false,
        payload: b"hello".to_vec(),
        primary_len: 5,
    };
    {
        let h = History::open(&dir, opts).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        h.checkpoint(epoch, ckpt::Kind::Epoch);
        until("writer to fail initial epoch write", || !h.healthy());
        for i in 0..50 {
            h.push(line(&format!("epoch-line-{i}")));
        }
        // Disk recovers before drop; drop seals all 50 lines and sends `Msg::Stop`.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert!(ckpt::read(&dir).unwrap().is_some(), "checkpoint write succeeded on drop");
    let reopened = History::open(&dir, Options::default()).unwrap();
    assert_eq!(reopened.next_seq(), 50, "all 50 buffered lines behind the epoch gate were dropped on History::drop");
}

/// Audit #4: `History::open` clamps `inner.cut` to `store.next_seq()` in memory without rewriting the `cut` file.
/// After a crash where `cut` was saved past flushed disk lines, new lines written after recovery are visible in
/// that run and then vanish silently on the next restart.
#[test]
fn stale_cut_file_after_crash_does_not_hide_new_lines_on_second_restart() {
    let scratch = Scratch::new();
    let dir = scratch.dir();
    {
        let h = History::open(&dir, Options::default()).unwrap();
        for i in 0..30 {
            h.push(line(&format!("old-{i}")));
        }
        assert!(h.wait(Duration::from_secs(2)));
    }
    // Simulate a crash right after `history.cut()` when seq 30..50 were still buffered in RAM.
    std::fs::write(dir.join("cut"), "50").unwrap();

    // Run 2 (recovery): open, write 20 new lines (seq 30..50), verify they are visible, close cleanly.
    {
        let h = History::open(&dir, Options::default()).unwrap();
        assert_eq!((h.visible_from(), h.next_seq()), (30, 30));
        for i in 0..20 {
            h.push(line(&format!("new-{i}")));
        }
        assert!(h.wait(Duration::from_secs(2)));
        assert_eq!((h.visible_from(), h.next_seq()), (30, 50));
    }

    // Run 3 (planned restart): the 20 new lines written in Run 2 must remain visible.
    let h3 = History::open(&dir, Options::default()).unwrap();
    assert_eq!(
        h3.visible_from(),
        30,
        "new lines 30..50 vanished on second restart: visible_from={}",
        h3.visible_from()
    );
}

/// Audit #6: after `cut_dir_to` empties the only remaining segment, `Store::open` removes those empty files and
/// returns the segment's `start_seq`. A second crash before any new line is appended then sees an empty folder
/// and resets `next_seq` backwards to `0`.
#[test]
fn double_crash_after_cut_to_only_segment_preserves_next_seq() {
    let scratch = Scratch::new();
    let opts = Options { segment_bytes: 100, ..Options::default() };
    twenty_lines(&scratch, &opts);
    let mut store = Store::open(&scratch.dir(), &opts).unwrap();
    store.evict_before(15).unwrap();
    let only_start = store.starts()[0];
    assert!(only_start > 0);
    drop(store);

    store::cut_dir_to(&scratch.dir(), only_start).unwrap();
    let first = Store::open(&scratch.dir(), &opts).unwrap();
    assert_eq!(first.next_seq(), only_start);
    drop(first);

    // Second crash before any line is written: `next_seq` must never move backwards to 0.
    let second = Store::open(&scratch.dir(), &opts).unwrap();
    assert_eq!(second.next_seq(), only_start, "second reopen reset next_seq to {}", second.next_seq());
}

/// Audit #23: `History::wait` only sends `Msg::Wake` when `seal()` moves lines out of `open`. If the backlog is
/// already sealed and sleeping in retry backoff after a transient disk error, `wait()` never wakes the writer even
/// after the disk recovers.
#[cfg(unix)]
#[test]
fn wait_wakes_writer_for_sealed_backlog_after_transient_error() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new();
    let dir = scratch.dir();
    let opts =
        Options { retry_first: Duration::from_secs(10), retry_max: Duration::from_secs(30), ..Options::default() };
    let h = History::open(&dir, opts).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    h.push(line("stuck-in-sealed"));
    h.flush(false);
    until("writer to observe disk error", || !h.healthy());

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        h.wait(Duration::from_millis(500)),
        "wait() timed out instead of waking the writer for an already-sealed batch"
    );
}
