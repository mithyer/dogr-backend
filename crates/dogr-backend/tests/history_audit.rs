#![cfg(unix)]
//! End-to-end failing audit cases covering restart handover, alternate screen, kept screen restore,
//! Unicode width/reflow consistency, narrow fetch/copy, and finished-terminal history events.
mod common;
use common::history::*;
use common::*;
use serde_json::{Value, json};
use std::io::BufRead;
use std::time::Duration;

fn message(c: &mut Conn, wait: Duration) -> Option<Value> {
    c.reader.get_ref().set_read_timeout(Some(wait)).unwrap();
    let mut line = String::new();
    c.reader.read_line(&mut line).ok().filter(|n| *n > 0)?;
    Some(serde_json::from_str(&line).unwrap())
}

/// Audit #1: planned `server restart` while a terminal is on the alternate screen calls `Tap::new(..., Start::Resume)`
/// on the alternate buffer in `rebuild()`, causing already-stored primary scrollback rows to be re-exported on exit.
#[test]
fn server_restart_while_on_alt_screen_does_not_duplicate_primary_history() {
    let s = small_memory();
    let body = "i=1; while [ $i -le 60 ]; do echo p$i; i=$((i+1)); done; \
                printf '\\033[?1049hIN_ALT'; w go; \
                printf '\\033[?1049l'; \
                j=1; while [ $j -le 60 ]; do echo q$j; j=$((j+1)); done; \
                echo ALL_DONE; w done";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    wait_until("entered alt screen", || text(&s, &t).contains("IN_ALT"));

    s.json(&["server", "restart"]);
    touch(&s, "go");
    wait_until("finished second half", || text(&s, &t).contains("ALL_DONE"));

    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 80);
    let ps: Vec<u32> = rows.iter().filter_map(|(_, txt)| txt.strip_prefix('p')?.parse().ok()).collect();
    let qs: Vec<u32> = rows.iter().filter_map(|(_, txt)| txt.strip_prefix('q')?.parse().ok()).collect();
    assert_eq!(ps, (1..=60).collect::<Vec<_>>(), "primary lines p1..p60 duplicated across alt-screen restart");
    assert_eq!(qs, (1..=60).collect::<Vec<_>>(), "primary lines q1..q60 corrupted across alt-screen restart");
    touch(&s, "done");
}

/// Audit #2: `handover()` does not persist `Placement::ref_row`, so a `server restart` after a `keep` respawn with
/// `restore_screen = true` resets extraction to active row 0 and exports the display-only old screen and banner.
#[test]
fn server_restart_after_kept_respawn_does_not_store_banner_or_duplicate_old_screen() {
    let s = small_memory_with("restore_screen = true\nshell = ['/bin/sh']\n");
    let body = "printf 'old1\\nold2\\nold3\\nold4\\nold5\\n'; exec sleep 100";
    let t = run(&s, &["--keep", "sh", "-c", body]);
    wait_until("initial output", || text(&s, &t).contains("old5"));
    let old_pid = get(&s, &t)["pid"].as_i64().unwrap();

    s.json(&["server", "stop"]);
    wait_until("new shell", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old_pid));
    wait_until("restored banner shown", || text(&s, &t).contains("this is a new shell"));

    s.json(&["server", "restart"]);
    s.json(&["send", &t, "i=1; while [ $i -le 40 ]; do echo new$i; i=$((i+1)); done; echo SENT_DONE"]);
    wait_until("new lines scrolled", || text(&s, &t).contains("SENT_DONE"));

    let mut c = s.connect();
    let banner = call(&mut c, "terminal.history.search", json!({"terminal": t, "query": "this is a new shell"}));
    assert!(banner["items"].as_array().unwrap().is_empty(), "display-only respawn banner stored in history: {banner}");
    let old = call(&mut c, "terminal.history.search", json!({"terminal": t, "query": "old3"}));
    assert_eq!(old["items"].as_array().unwrap().len(), 1, "old3 duplicated in history after restart: {old}");
}

/// Audit #5: `Extractor::finish` returns early when `screen.alt_screen()` is true, dropping every unexported
/// primary-screen line printed before entering a full-screen program that exits or is killed on alt screen.
#[test]
fn exiting_while_on_alt_screen_preserves_unexported_primary_lines() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", "echo primary-a; echo primary-b; echo primary-c; printf '\\033[?1049hALT_APP'"]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");

    let mut c = s.connect();
    let found = call(&mut c, "terminal.history.search", json!({"terminal": t, "query": "primary-b"}));
    assert!(
        !found["items"].as_array().unwrap().is_empty(),
        "primary lines before alt screen lost on exit; fetch={:?}",
        all_rows(&mut c, &t, 80)
    );
}

/// Audit #9: when a program disables DEC mode 2027 (grapheme clustering, as tmux and legacy TUIs do) and outputs
/// ZWJ emoji sequences, `terminal.history.metrics` and `terminal.history.fetch` disagree on the total visual rows.
#[test]
fn metrics_total_rows_matches_fetch_when_program_disables_mode_2027() {
    let s = small_memory();
    let body = "printf '\\033[?2027laa👨‍👩‍👧‍👦bb\\n'; i=1; while [ $i -le 40 ]; do echo m$i; i=$((i+1)); done";
    let t = run(&s, &["sh", "-c", body]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");

    let mut c = s.connect();
    let m = call(&mut c, "terminal.history.metrics", json!({"terminal": t, "cols": 3, "rows": 24}));
    assert_eq!(m["state"], "ok");
    let reported = m["total_visual_rows"].as_u64().unwrap();
    let fetched = all_rows(&mut c, &t, 3).len() as u64;
    assert_eq!(reported, fetched, "metrics reported {reported} rows at cols=3 while fetch returned {fetched}");
}

/// Audit #14: `terminal.history.fetch` and `copy` allow `cols = 1`, where painting wide characters into a 1-column
/// scratch terminal silently drops every CJK/emoji character (replacing it with a space).
#[test]
fn fetch_and_copy_at_cols_1_preserve_wide_characters() {
    let s = small_memory();
    let body = "printf 'hello中world\\n'; i=1; while [ $i -le 30 ]; do echo x$i; i=$((i+1)); done";
    let t = run(&s, &["sh", "-c", body]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");

    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 1);
    let joined: String = rows.iter().map(|(_, txt)| txt.as_str()).collect();
    assert!(joined.contains('中'), "fetch at cols=1 dropped '中': {:?}", &rows[..rows.len().min(12)]);

    let copied = call(
        &mut c,
        "terminal.history.copy",
        json!({
            "terminal": t,
            "cols": 1,
            "start_anchor": {"seq": 0, "sub_wrap": 0},
            "start_col": 0,
            "end_anchor": {"seq": 0, "sub_wrap": 20},
            "end_col": 0
        }),
    );
    assert!(copied["text"].as_str().unwrap().contains('中'), "copy at cols=1 dropped '中': {copied}");
}

/// Audit #16: `Extractor::at_cursor` only tracks `painted` when `row <= screen.scrollback_rows()` (Windows).
/// On Unix, once new output pushes the restored screen and banner into scrollback, `dgrn read` hides the banner
/// even though it still lives in scrollback.
#[test]
fn unix_kept_restore_screen_read_keeps_banner_while_in_scrollback() {
    let s = small_memory_with("restore_screen = true\nshell = ['/bin/sh']\n");
    let t = run(&s, &["--keep", "sh", "-c", "printf 'prev1\\nprev2\\n'; exec sleep 100"]);
    wait_until("initial output", || text(&s, &t).contains("prev2"));
    let old_pid = get(&s, &t)["pid"].as_i64().unwrap();

    s.json(&["server", "stop"]);
    wait_until("new shell", || get(&s, &t)["pid"].as_i64().is_some_and(|p| p != old_pid));
    wait_until("restored banner shown", || text(&s, &t).contains("this is a new shell"));

    s.json(&["send", &t, "i=1; while [ $i -le 26 ]; do echo after$i; i=$((i+1)); done; echo DONE_SCROLL"]);
    wait_until("new lines printed", || text(&s, &t).contains("DONE_SCROLL"));

    let out = text(&s, &t);
    assert!(out.contains("this is a new shell"), "banner still in scrollback was hidden by dgrn read: {out:?}");
}

/// Audit #25: querying `terminal.history.metrics` on a finished terminal reopens its history into `st.histories`,
/// causing `announce_histories` on the next tick to emit a spurious `history` event for an immutable terminal.
#[test]
fn finished_terminal_metrics_query_does_not_emit_history_event() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", "i=1; while [ $i -le 40 ]; do echo f$i; i=$((i+1)); done"]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    s.json(&["server", "restart"]);

    let mut sub = s.connect();
    sub.call(1, "events.subscribe", json!({"terminal": t, "history": true}));

    let mut c = s.connect();
    let m = call(&mut c, "terminal.history.metrics", json!({"terminal": t, "cols": 80, "rows": 24}));
    assert_eq!(m["state"], "ok");

    let mut events = Vec::new();
    while let Some(ev) = message(&mut sub, Duration::from_millis(600)) {
        if ev["method"] == "event" && ev["params"]["type"] == "history" {
            events.push(ev);
        }
    }
    assert!(events.is_empty(), "read-only metrics on finished terminal emitted spurious history event(s): {events:?}");
}
