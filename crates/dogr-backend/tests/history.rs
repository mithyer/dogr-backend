#![cfg(unix)]
//! A terminal's stored history: reads go back past the screen's memory, a restart loses no line, a cleared
//! scrollback stays cleared, and removing a terminal removes its history.
mod common;
use common::*;

/// A session whose screen memory holds only a few hundred lines, so reads must come from the stored history.
fn small_memory() -> Session {
    let s = Session::new();
    let path = s.root.join("config/dogr-backend/config.toml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "headless = \"80x24\"\nhistory_mb = 0.05\n").unwrap();
    s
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
