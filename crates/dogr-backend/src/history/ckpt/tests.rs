use super::*;
use crate::history::{History, Line, Options};

/// A checkpoint that counts `committed` lines.
fn ckpt(committed: u64) -> Ckpt {
    Ckpt {
        cols: 80,
        rows: 24,
        committed_next_seq: committed,
        holder_raw_offset: 4096,
        pending_rows: 3,
        ref_row: 7,
        alt_screen: true,
        alt_painted: false,
        payload: b"\x1b[?7hpayload".to_vec(),
        primary_len: 6,
    }
}

/// Take the checkpoint that is due, the way the writer does: copy it out, then say it is done.
fn take(slot: &mut Slot, now: Instant, on_disk: u64) -> Option<Ckpt> {
    let (generation, ckpt) = slot.due(now, on_disk)?;
    slot.done(generation);
    Some(ckpt)
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("dgrn-ckpt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_checkpoint_survives_a_round_trip_through_the_file() {
    let dir = scratch("round");
    assert_eq!(read(&dir).unwrap(), None, "no file, no checkpoint");
    write(&dir, &ckpt(42)).unwrap();
    assert_eq!(read(&dir).unwrap(), Some(ckpt(42)));
    // A second write replaces the first whole, and leaves no temporary file behind.
    write(&dir, &ckpt(43)).unwrap();
    assert_eq!(read(&dir).unwrap().unwrap().committed_next_seq, 43);
    assert!(!dir.join("ckpt.tmp").exists());
    remove(&dir);
    assert_eq!(read(&dir).unwrap(), None);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_torn_file_is_an_error_not_a_checkpoint() {
    let whole = ckpt(1).encode();
    // Every shorter prefix is a torn write; one more byte than the payload says is a different file.
    for len in 0..whole.len() {
        assert!(Ckpt::decode(&whole[..len]).is_err(), "a prefix of {len} bytes decoded");
    }
    let mut longer = whole.clone();
    longer.push(0);
    assert!(Ckpt::decode(&longer).is_err());
    let mut other = whole;
    other[0] = b'X';
    assert!(Ckpt::decode(&other).is_err(), "a wrong magic is not ours");
}

#[test]
fn a_checkpoint_waits_for_the_lines_it_counts() {
    let mut slot = Slot::default();
    let now = Instant::now();
    slot.offer(ckpt(10), Kind::Cadence, now);
    assert!(take(&mut slot, now, 9).is_none(), "line 9 is not on disk yet");
    assert_eq!(take(&mut slot, now, 10).map(|c| c.committed_next_seq), Some(10));
    assert!(take(&mut slot, now, 10).is_none(), "taken once");
}

#[test]
fn a_resize_waits_for_the_drag_to_stop_and_the_newest_one_wins() {
    let mut slot = Slot::default();
    let t0 = Instant::now();
    slot.offer(ckpt(1), Kind::Resize, t0);
    // Sixty frames a second for a second: each re-arms the wait, so nothing is due during the drag.
    let mut t = t0;
    for i in 2..=60 {
        t += Duration::from_millis(16);
        slot.offer(ckpt(i), Kind::Resize, t);
        assert!(take(&mut slot, t, 1000).is_none(), "written in the middle of a drag");
    }
    assert_eq!(slot.deadline(), Some(t + RESIZE_DELAY));
    assert_eq!(take(&mut slot, t + RESIZE_DELAY, 1000).map(|c| c.committed_next_seq), Some(60), "one write, the last");
}

#[test]
fn a_cadence_checkpoint_inside_the_resize_wait_is_not_overwritten_by_the_older_resize() {
    let mut slot = Slot::default();
    let t0 = Instant::now();
    slot.offer(ckpt(5), Kind::Resize, t0);
    // Output went on after the resize: the newer capture replaces it and is due at once.
    slot.offer(ckpt(9), Kind::Cadence, t0 + Duration::from_millis(10));
    assert_eq!(slot.deadline(), None);
    assert_eq!(take(&mut slot, t0 + Duration::from_millis(10), 9).map(|c| c.committed_next_seq), Some(9));
    assert!(take(&mut slot, t0 + RESIZE_DELAY * 2, 9).is_none(), "the resize capture did not come back");
}

#[test]
fn lines_of_an_epoch_wait_until_its_checkpoint_is_written_even_when_a_newer_capture_replaces_it() {
    let mut slot = Slot::default();
    let t0 = Instant::now();
    assert_eq!(slot.gate(), None);
    slot.offer(ckpt(0), Kind::Epoch, t0);
    assert_eq!(slot.gate(), Some(0), "no line from seq 0 on before the checkpoint");
    // A resize capture replaces the epoch one: it keeps the gate and is due at once, not 100 ms later.
    slot.offer(ckpt(0), Kind::Resize, t0);
    assert_eq!(slot.gate(), Some(0));
    assert_eq!(slot.deadline(), None);
    assert!(take(&mut slot, t0, 0).is_some());
    assert_eq!(slot.gate(), None, "written: the lines may follow");
}

#[test]
fn a_newer_checkpoint_survives_the_write_of_an_older_one() {
    let mut slot = Slot::default();
    let now = Instant::now();
    slot.offer(ckpt(1), Kind::Cadence, now);
    let (generation, old) = slot.due(now, 5).unwrap();
    // The writer is writing `old` outside the lock; the core offers a newer capture meanwhile.
    slot.offer(ckpt(2), Kind::Cadence, now);
    slot.done(generation);
    assert_eq!(old.committed_next_seq, 1);
    assert_eq!(take(&mut slot, now, 5).map(|c| c.committed_next_seq), Some(2), "the newer one is still waiting");
}

#[test]
fn a_checkpoint_that_failed_to_write_stays_and_keeps_its_gate() {
    let mut slot = Slot::default();
    let now = Instant::now();
    slot.offer(ckpt(0), Kind::Epoch, now);
    assert!(slot.due(now, 0).is_some());
    // No `done`: the write failed. It is offered again, and the lines still wait for it.
    assert!(slot.due(now, 0).is_some());
    assert_eq!(slot.gate(), Some(0));
}

#[test]
fn clearing_drops_the_waiting_checkpoint_and_its_gate() {
    let mut slot = Slot::default();
    slot.offer(ckpt(0), Kind::Epoch, Instant::now());
    slot.clear();
    assert_eq!(slot.gate(), None);
    assert!(take(&mut slot, Instant::now(), u64::MAX).is_none());
}

// The writer side: a `History` orders the checkpoint against its lines.

fn line(text: &str) -> Line {
    Line { text: text.into(), style: b"S".to_vec(), display_cols: text.len() as u32, flags: 0 }
}

/// Wait up to five seconds for a condition.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Fast retries so a failing write does not wait seconds.
fn quick() -> Options {
    Options { retry_first: Duration::from_millis(10), retry_max: Duration::from_millis(40), ..Options::default() }
}

#[test]
fn a_checkpoint_is_written_after_the_lines_it_counts() {
    let dir = scratch("lines");
    let history = History::open(&dir, Options::default()).unwrap();
    for i in 0..3 {
        history.push(line(&format!("l{i}")));
    }
    // The three lines are still in the open batch: the checkpoint seals them, counts them and waits for them.
    history.checkpoint(ckpt(0), Kind::Cadence);
    until("the checkpoint file", || read(&dir).unwrap().is_some());
    assert_eq!(read(&dir).unwrap().unwrap().committed_next_seq, 3);
    assert_eq!(history.on_disk(), 3, "its lines were on disk first");
    drop(history);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_epoch_checkpoint_is_on_disk_before_the_first_line_of_its_epoch() {
    let dir = scratch("epoch");
    let history = History::open(&dir, quick()).unwrap();
    // A directory where the temporary file goes makes the checkpoint fail until it is removed.
    std::fs::create_dir(dir.join("ckpt.tmp")).unwrap();
    history.checkpoint(ckpt(0), Kind::Epoch);
    history.push(line("first of the epoch"));
    history.flush(true);
    // Wait for the writer to try and fail (a fixed sleep is a guess a loaded machine can lose), then give it a
    // moment more to wrongly write the line: waiting longer can only make the check stricter, never flaky.
    until("the writer to notice the failing disk", || !history.healthy());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(history.on_disk(), 0, "the line was written without the checkpoint");
    assert!(!history.healthy(), "a checkpoint that cannot be written is a failing disk");
    std::fs::remove_dir(dir.join("ckpt.tmp")).unwrap();
    assert!(history.wait(Duration::from_secs(5)));
    assert!(read(&dir).unwrap().is_some(), "the line came after the checkpoint");
    assert!(history.healthy());
    drop(history);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_resize_drag_writes_one_checkpoint_after_it_stops() {
    let dir = scratch("drag");
    let history = History::open(&dir, Options::default()).unwrap();
    for i in 1..=5u64 {
        history.checkpoint(Ckpt { holder_raw_offset: i, ..ckpt(0) }, Kind::Resize);
    }
    assert!(read(&dir).unwrap().is_none(), "written in the middle of a drag");
    until("the checkpoint file", || read(&dir).unwrap().is_some());
    assert_eq!(read(&dir).unwrap().unwrap().holder_raw_offset, 5, "the last capture, not an earlier one");
    drop(history);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn resetting_removes_the_file_and_drops_a_waiting_checkpoint() {
    let dir = scratch("reset");
    let history = History::open(&dir, Options::default()).unwrap();
    history.checkpoint(ckpt(0), Kind::Cadence);
    until("the checkpoint file", || read(&dir).unwrap().is_some());
    history.checkpoint(ckpt(0), Kind::Resize);
    history.reset_checkpoint();
    until("the file to go", || read(&dir).unwrap().is_none());
    // The waiting resize capture was dropped with it: nothing comes back after its wait.
    std::thread::sleep(RESIZE_DELAY * 3);
    assert!(read(&dir).unwrap().is_none());
    drop(history);
    std::fs::remove_dir_all(&dir).ok();
}

/// Audit #24: when a later `Resize` checkpoint replaces an unwritten `Epoch` checkpoint after lines of the new
/// epoch were already pushed, the gate must stay at the epoch's `committed_next_seq` so new-epoch lines cannot be
/// written to disk before a new-epoch checkpoint lands.
#[test]
fn resize_replacing_pending_epoch_keeps_epoch_gate() {
    let mut slot = Slot::default();
    let now = Instant::now();
    slot.offer(ckpt(10), Kind::Epoch, now);
    assert_eq!(slot.gate(), Some(10));

    // Lines 10..30 of the new epoch arrived before the writer persisted the Epoch checkpoint, then a resize ran.
    slot.offer(ckpt(30), Kind::Resize, now);
    assert_eq!(
        slot.gate(),
        Some(10),
        "gate jumped from 10 to {:?}, allowing new-epoch lines 10..30 onto disk before any new-epoch checkpoint",
        slot.gate()
    );
}
