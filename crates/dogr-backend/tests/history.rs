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
