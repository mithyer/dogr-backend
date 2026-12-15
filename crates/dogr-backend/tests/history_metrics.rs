#![cfg(unix)]
//! `terminal.history.metrics` on real terminals: a row count that is the one paging finds, at every width, for
//! a live terminal, a finished one and one on another machine; and the refusals and states it reports.
mod common;
use common::history::*;
use common::*;
use serde_json::{Value, json};

/// The counts at a width once they are ready: asks again while the core says it is still building.
fn counted(c: &mut Conn, t: &str, cols: u16) -> Value {
    let mut result = Value::Null;
    wait_until("the rows to be counted", || {
        result = call(c, "terminal.history.metrics", json!({"terminal": t, "cols": cols, "rows": 24}));
        result["state"] != "building"
    });
    result
}

/// What `metrics` says about a call that must fail: the kind of its error.
fn refused(c: &mut Conn, t: &str, cols: u16) -> Value {
    c.call(1, "terminal.history.metrics", json!({"terminal": t, "cols": cols, "rows": 24}))["error"]["data"]["kind"]
        .clone()
}

#[test]
fn the_total_is_the_number_of_rows_paging_back_finds_at_each_width() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(&s, &t).contains("n3000"));
    let mut c = s.connect();
    for cols in [80, 7, 2] {
        let m = counted(&mut c, &t, cols);
        assert_eq!(m["state"], "ok", "{m}");
        assert_eq!(m["total_visual_rows"], all_rows(&mut c, &t, cols).len(), "at {cols} columns: {m}");
    }
    // The bounds are the ones `fetch` reports.
    let m = counted(&mut c, &t, 80);
    let newest = fetch(&mut c, &t, 80, json!({"tail": true}));
    assert_eq!(m["live_start_seq"], newest["live_start_seq"]);
    assert_eq!(m["alt_screen"], false);
}

#[test]
fn the_alternate_screen_is_reported_and_adds_no_rows() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, "echo before; printf '\\033[?1049h'; echo inside; w go")]);
    wait_until("the full-screen program", || text(&s, &t).contains("inside"));
    let mut c = s.connect();
    let m = counted(&mut c, &t, 80);
    assert_eq!(m["alt_screen"], true, "{m}");
    // The live part is empty, as it is for `fetch`: the same rows are paged.
    assert_eq!(m["total_visual_rows"], all_rows(&mut c, &t, 80).len(), "{m}");
}

#[test]
fn a_finished_terminal_is_counted_again_and_again() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", "echo hello; echo bye"]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    let mut c = s.connect();
    let first = counted(&mut c, &t, 80);
    assert_eq!(first["state"], "ok", "{first}");
    assert_eq!(first["total_visual_rows"], all_rows(&mut c, &t, 80).len(), "{first}");
    // A page read in between and a second width leave the first one as it was.
    counted(&mut c, &t, 5);
    assert_eq!(counted(&mut c, &t, 80)["total_visual_rows"], first["total_visual_rows"]);
}

#[test]
fn a_width_of_one_a_missing_terminal_and_a_turned_off_history_are_told_apart() {
    let s = small_memory();
    let t = run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    assert_eq!(refused(&mut c, &t, 1), "invalid_params");
    assert_eq!(refused(&mut c, &t, 0), "invalid_params");
    assert_eq!(refused(&mut c, "t999", 80), "not_found");

    let off = small_memory_with("history_disk_mb = 0\n");
    let t = run(&off, &["sleep", "100"]);
    let m = counted(&mut off.connect(), &t, 80);
    assert_eq!(m["state"], "disabled", "{m}");
    assert!(m.get("total_visual_rows").is_none(), "nothing was counted: {m}");
}

#[test]
fn a_terminal_on_another_machine_is_counted_through_its_route() {
    let rohan = small_memory();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let there = run(&s, &["--on", "rohan", "sh", "-c", "echo remote-line; sleep 100"]);
    wait_until("it printed", || text(&s, &there).contains("remote-line"));
    let mut c = s.connect();
    let m = counted(&mut c, &there, 80);
    assert_eq!(m["total_visual_rows"], all_rows(&mut c, &there, 80).len(), "{m}");
    assert_eq!(refused(&mut c, "rohan/t999", 80), "not_found");
}
