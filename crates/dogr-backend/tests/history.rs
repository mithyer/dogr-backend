#![cfg(unix)]
//! A terminal's stored history: reads go back past the screen's memory, a restart loses no line, a cleared
//! scrollback stays cleared, and removing a terminal removes its history.
mod common;
use common::*;

/// A session whose screen memory holds only a few hundred lines, so reads must come from the stored history.
fn small_memory() -> Session {
    small_memory_with("")
}
/// Like [`small_memory`], with more settings for config.toml.
fn small_memory_with(more: &str) -> Session {
    let s = Session::new();
    let path = s.root.join("config/dogr-backend/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("headless = \"80x24\"\nhistory_mb = 0.05\n{more}")).unwrap();
    s
}
/// Bytes of the files in a terminal's history folder (0 when there is none).
fn folder_bytes(folder: &std::path::Path) -> u64 {
    std::fs::read_dir(folder).map_or(0, |d| d.map(|e| e.unwrap().metadata().unwrap().len()).sum())
}

/// The numbers `n<k>` found in the text, in order.
fn numbers(text: &str) -> Vec<u32> {
    text.lines().filter_map(|l| l.strip_prefix('n')?.parse().ok()).collect()
}

/// Everything the terminal ever printed, as `terminal.read` gives it, and whether the read says it is whole.
fn everything(s: &Session, t: &str) -> (String, bool) {
    let r = s.json(&["read", t, "--lines", "100000"]);
    (r["text"].as_str().unwrap().to_string(), r["complete"] == true)
}

// TEST target for history/tap.rs, runtime/holders.rs (adoption), runtime.rs (handover), api/stored.rs
#[test]
fn a_restart_in_the_middle_of_output_loses_and_repeats_no_line() {
    let s = small_memory();
    let body = "i=1; while [ $i -le 3000 ]; do echo n$i; i=$((i+1)); done; w go; \
                while [ $i -le 6000 ]; do echo n$i; i=$((i+1)); done; sleep 100";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    wait_until("first half", || text(&s, &t).contains("n3000"));
    let (before, whole) = everything(&s, &t);
    assert_eq!(numbers(&before), (1..=3000).collect::<Vec<_>>(), "read back past the screen's memory");
    assert!(whole);
    s.json(&["server", "restart"]);
    touch(&s, "go");
    wait_until("second half", || text(&s, &t).contains("n6000"));
    let (after, whole) = everything(&s, &t);
    assert_eq!(numbers(&after), (1..=6000).collect::<Vec<_>>(), "each line once, in order");
    assert!(whole, "nothing is missing");
}

#[test]
fn a_cleared_scrollback_stays_cleared_and_a_removed_terminal_leaves_no_history() {
    let s = small_memory();
    let body = "i=1; while [ $i -le 500 ]; do echo n$i; i=$((i+1)); done; printf '\\033[3J'; echo after-clear; w go";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    wait_until("after the clear", || text(&s, &t).contains("after-clear"));
    let (text, _) = everything(&s, &t);
    assert!(numbers(&text).len() < 100, "what the program erased is not read back: {} lines", numbers(&text).len());
    assert!(text.contains("after-clear"));
    let folder = s.root.join("state/dogr-backend/test/history").join(&t);
    assert!(folder.is_dir(), "{folder:?}");
    touch(&s, "go");
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    s.json(&["rm", &t]);
    wait_until("history folder removed", || !folder.exists());
}
// TEST target for history/store.rs and history/buffer.rs (eviction), config.rs (`history_disk_mb`)
#[test]
fn a_terminal_keeps_only_the_newest_output_that_fits_its_disk_limit() {
    let s = small_memory_with("history_disk_mb = 1\n");
    let t = run(&s, &["sh", "-c", &script(&s, "seq 1 150000 | sed 's/^/n/'; echo printed; w go")]);
    let folder = s.root.join("state/dogr-backend/test/history").join(&t);
    wait_until_for("the oldest lines to be evicted", std::time::Duration::from_secs(30), || {
        let (text, _) = everything(&s, &t);
        let n = numbers(&text);
        n.last() == Some(&150000) && n.first() > Some(&1)
    });
    let (text, _) = everything(&s, &t);
    let n = numbers(&text);
    assert_eq!(n, (n[0]..=150000).collect::<Vec<_>>(), "what is kept is the newest run, with no hole");
    // The limit holds to within the segment being written (1 MiB at this limit).
    assert!(folder_bytes(&folder) <= 3 << 20, "{} bytes on disk", folder_bytes(&folder));
}
// TEST target for runtime/histories.rs (`history`)
#[test]
fn a_zero_disk_limit_stores_no_history() {
    let s = small_memory_with("history_disk_mb = 0\n");
    let body = "i=1; while [ $i -le 3000 ]; do echo n$i; i=$((i+1)); done; echo printed; w go";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    wait_until("printed", || text(&s, &t).contains("printed"));
    let (text, _) = everything(&s, &t);
    assert!(numbers(&text).len() < 3000, "only the screen's memory is left to read: {} lines", numbers(&text).len());
    assert!(!s.root.join("state/dogr-backend/test/history").join(&t).exists());
}

/// The checkpoint in a terminal's history folder, if there is one.
fn checkpoint(folder: &std::path::Path) -> Option<dogr_backend::history::ckpt::Ckpt> {
    dogr_backend::history::ckpt::read(folder).unwrap()
}

// TEST target for history/tap.rs (epoch, quiet, finish), runtime/histories.rs (`flush_quiet_histories`)
#[test]
fn a_paused_terminal_gets_a_checkpoint_and_a_finished_one_has_none() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", &script(&s, "echo hello; w go")]);
    let folder = s.root.join("state/dogr-backend/test/history").join(&t);
    // The first checkpoint is taken when the terminal starts: the empty screen, before any output.
    wait_until("the first checkpoint", || checkpoint(&folder).is_some());
    wait_until("the output", || text(&s, &t).contains("hello"));
    let printed = std::time::Instant::now();
    // The output pauses: a checkpoint of the screen as it is follows after the quiet time, not at once.
    wait_until_for("the checkpoint of the pause", std::time::Duration::from_secs(8), || {
        checkpoint(&folder).is_some_and(|c| c.holder_raw_offset > 0)
    });
    let waited = printed.elapsed();
    assert!(waited >= std::time::Duration::from_millis(1500), "taken after only {waited:?}");
    assert_eq!(checkpoint(&folder).unwrap().holder_raw_offset, "hello\r\n".len() as u64);
    // The program ends: nothing is left to rebuild, and what it printed is still read.
    touch(&s, "go");
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    wait_until("the checkpoint to go", || checkpoint(&folder).is_none());
    assert!(text(&s, &t).contains("hello"));
}

// TEST target for runtime/holders.rs (adoption keeps `raw_offset`; `adopt().nudge()` takes no checkpoint)
#[test]
fn a_restart_counts_the_holders_output_on_and_takes_no_checkpoint_of_its_own() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", &script(&s, "echo hello; w go; echo again; w stop")]);
    let folder = s.root.join("state/dogr-backend/test/history").join(&t);
    wait_until_for("the checkpoint of the pause", std::time::Duration::from_secs(8), || {
        checkpoint(&folder).is_some_and(|c| c.holder_raw_offset > 0)
    });
    let before = std::fs::read(folder.join("ckpt")).unwrap();
    s.json(&["server", "restart"]);
    // Adopting the terminal (and its resize nudge) writes nothing; give a checkpoint time to appear if one would.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(std::fs::read(folder.join("ckpt")).unwrap(), before);
    // New output continues the holder's count, so the next checkpoint says exactly where the screen stands.
    touch(&s, "go");
    wait_until_for("the checkpoint after the restart", std::time::Duration::from_secs(8), || {
        checkpoint(&folder).is_some_and(|c| c.holder_raw_offset > "hello\r\n".len() as u64)
    });
    assert_eq!(checkpoint(&folder).unwrap().holder_raw_offset, "hello\r\nagain\r\n".len() as u64);
    touch(&s, "stop");
}

/// Kill the core with SIGKILL, as a crash does, and wait until it is gone. Its holder and the terminals live on.
fn crash_core(s: &Session) {
    let pid = s.json(&["server", "status"])["pid"].as_i64().unwrap();
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    wait_until("core gone", || !pid_alive(pid));
}

/// How many lines the files in a history folder hold, counted from the sizes of their index files (a 16-byte header,
/// then 24 bytes a line: `store.rs`), so a core that is writing them is not disturbed.
fn lines_on_disk(folder: &std::path::Path) -> u64 {
    let sizes = std::fs::read_dir(folder).into_iter().flatten().flatten();
    sizes
        .filter(|e| e.path().extension().is_some_and(|x| x == "idx"))
        .map(|e| e.metadata().unwrap().len().saturating_sub(16) / 24)
        .sum()
}

/// The bytes the terminal gets for the lines `n<from>` to `n<to>`.
fn bytes_of_lines(from: u32, to: u32) -> u64 {
    (from..=to).map(|i| format!("n{i}\r\n").len() as u64).sum()
}

// TEST target for runtime/rebuild.rs (`restore_from_checkpoint`), history/store.rs (`cut_dir_to`),
// history/tap.rs (`Tap::restore`), history/recover.rs (`plan`)
#[test]
fn a_crash_in_the_middle_of_output_loses_and_repeats_no_line() {
    let s = small_memory();
    let body = "i=1; while [ $i -le 1500 ]; do echo n$i; i=$((i+1)); done; w a; \
                while [ $i -le 21500 ]; do echo n$i; i=$((i+1)); done; w b; \
                while [ $i -le 23000 ]; do echo n$i; i=$((i+1)); done; sleep 100";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    let folder = s.root.join("state/dogr-backend/test/history").join(&t);
    let first = bytes_of_lines(1, 1500);
    wait_until_for("the checkpoint of the first pause", std::time::Duration::from_secs(8), || {
        checkpoint(&folder).is_some_and(|c| c.holder_raw_offset == first)
    });
    let stale = checkpoint(&folder).unwrap();
    // Many more lines are stored, and the core dies before the next checkpoint (which comes after 2 s of quiet).
    // A batch of 4096 lines is written as soon as it is full, so the folder runs ahead of the checkpoint.
    touch(&s, "a");
    wait_until("the second batch", || text(&s, &t).contains("n21500"));
    wait_until("lines on disk past the checkpoint", || lines_on_disk(&folder) > stale.committed_next_seq + 1000);
    crash_core(&s);
    assert_eq!(checkpoint(&folder).unwrap(), stale, "the core was killed after the next checkpoint: too slow");
    // Output with no core running is kept by the holder.
    touch(&s, "b");
    wait_until_for("the third batch", std::time::Duration::from_secs(8), || text(&s, &t).contains("n23000"));
    // The screen was replayed, so the read does not call itself complete; the lines are what this test is about.
    assert_eq!(get(&s, &t)["screen"], "inexact");
    let (after, _) = everything(&s, &t);
    assert_eq!(numbers(&after), (1..=23000).collect::<Vec<_>>(), "each line once, in order");
}

// TEST target for runtime/rebuild.rs (`rebuild`: the epoch checkpoint after a rebuild from the whole tail)
#[test]
fn a_crash_with_no_checkpoint_leaves_one_that_a_second_crash_can_use() {
    let s = small_memory();
    let body = "i=1; while [ $i -le 1500 ]; do echo n$i; i=$((i+1)); done; w a; \
                while [ $i -le 3000 ]; do echo n$i; i=$((i+1)); done; w b; sleep 100";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    let folder = s.root.join("state/dogr-backend/test/history").join(&t);
    wait_until("the first batch", || text(&s, &t).contains("n1500"));
    crash_core(&s);
    // No checkpoint (a build before checkpoints, or a failed write): the screen is rebuilt from the whole tail. The
    // lines were still in the core's memory, so only what the 50 KB screen kept comes back.
    std::fs::remove_file(folder.join("ckpt")).unwrap();
    assert_eq!(get(&s, &t)["state"], "live");
    let (one, _) = everything(&s, &t);
    assert!(numbers(&one).ends_with(&[1500]));
    wait_until_for("the checkpoint of the rebuilt run", std::time::Duration::from_secs(8), || {
        checkpoint(&folder).is_some()
    });
    // The second crash rebuilds from that checkpoint, not from the whole tail again: what the first one left is
    // neither cut away nor stored twice, and reads still start where they did.
    crash_core(&s);
    touch(&s, "a");
    wait_until_for("the second batch", std::time::Duration::from_secs(8), || text(&s, &t).contains("n3000"));
    let (two, _) = everything(&s, &t);
    let want: Vec<u32> = numbers(&one).into_iter().chain(1501..=3000).collect();
    assert_eq!(numbers(&two), want, "the lines of the first crash are still there, once");
    touch(&s, "b");
}
