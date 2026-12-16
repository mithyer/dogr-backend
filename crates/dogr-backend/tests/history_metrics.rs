#![cfg(unix)]
//! `terminal.history.metrics` on real terminals: a row count that is the one paging finds, at every width, for
//! a live terminal, a finished one and one on another machine; and the refusals and states it reports.
mod common;
use common::history::*;
use common::*;
use serde_json::{Value, json};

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
    for cols in [80, 7, 2, 1] {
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
fn at_one_column_the_total_counts_wide_and_joined_characters_as_fetch_does() {
    let s = small_memory();
    // A wide character, a flag (two regional indicators) and a heart with a variation selector, in octal escapes.
    let body = "printf 'hello\\344\\270\\255world \\360\\237\\207\\257\\360\\237\\207\\265 \\342\\235\\244\\357\\270\\217 end\\n'; \
                i=1; while [ $i -le 30 ]; do echo x$i; i=$((i+1)); done";
    let t = run(&s, &["sh", "-c", body]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    let mut c = s.connect();
    for cols in [1, 2, 3] {
        let m = counted(&mut c, &t, cols);
        assert_eq!(m["total_visual_rows"], all_rows(&mut c, &t, cols).len(), "at {cols} columns: {m}");
    }
}

#[test]
fn a_width_of_zero_a_missing_terminal_and_a_turned_off_history_are_told_apart() {
    let s = small_memory();
    let t = run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    // One column is a width like any other (Audit #14); only none at all is refused.
    assert_eq!(counted(&mut c, &t, 1)["state"], "ok");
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

/// The rows of a page as `all_rows` lists them: the row's place in its line, and its text.
fn listed(page: &Value) -> Vec<(Value, String)> {
    let rows = page["rows"].as_array().unwrap();
    rows.iter().map(|r| (json!({"seq": r["seq"], "sub_wrap": r["sub_wrap"]}), row_text(r))).collect()
}

#[test]
fn a_page_around_a_scrollbar_row_holds_that_row_and_numbers_its_first_row() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(&s, &t).contains("n3000"));
    let mut c = s.connect();
    for cols in [80, 7] {
        let all = all_rows(&mut c, &t, cols);
        let total = all.len() as u64;
        assert_eq!(counted(&mut c, &t, cols)["total_visual_rows"], total);
        // The first row, one inside the disk, rows of the live screen, and one past the last. Five rows a page, so a
        // row is only found when the core placed it right.
        for row in [0, 1, total / 2, total - 10, total - 1, total + 50] {
            let params =
                json!({"terminal": t, "cols": cols, "rows": 24, "limit": 5, "target": {"around": {"visual_row": row}}});
            let page = call(&mut c, "terminal.history.fetch", params);
            let (first, rows) = (page["first_visual_row"].as_u64().unwrap(), listed(&page));
            let want = &all[first as usize..first as usize + rows.len()];
            assert_eq!(rows, want, "the page's rows are those numbered from {first}: {cols} columns, row {row}");
            let row = row.min(total - 1);
            assert!(first <= row && row < first + rows.len() as u64, "row {row} is in {first}..+{}", rows.len());
            assert_eq!(page["total_visual_rows"], total);
        }
    }
}

#[test]
fn a_page_is_numbered_only_when_its_width_was_counted_before() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(&s, &t).contains("n3000"));
    let mut c = s.connect();
    let cold = fetch(&mut c, &t, 80, json!({"tail": true}));
    assert!(cold.get("first_visual_row").is_none() && cold.get("total_visual_rows").is_none(), "{cold}");
    // Fetching started no count: the first metrics call is the one that does.
    let m = counted(&mut c, &t, 80);
    let page = fetch(&mut c, &t, 80, json!({"tail": true}));
    let first = page["first_visual_row"].as_u64().unwrap();
    assert_eq!(
        first + listed(&page).len() as u64,
        m["total_visual_rows"].as_u64().unwrap(),
        "the newest rows end the count"
    );
    assert_eq!(page["total_visual_rows"], m["total_visual_rows"]);
    // Fetch starts no count at any width, one column included, and still pages.
    let narrow = fetch(&mut c, &t, 1, json!({"tail": true}));
    assert!(narrow.get("total_visual_rows").is_none() && !narrow["rows"].as_array().unwrap().is_empty(), "{narrow}");
}

#[test]
fn around_needs_exactly_one_of_an_anchor_and_a_row() {
    let s = small_memory();
    let t = run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    let mut kind = |cols: u16, around: Value| {
        let params = json!({"terminal": t, "cols": cols, "rows": 24, "target": {"around": around}});
        c.call(1, "terminal.history.fetch", params)["error"]["data"]["kind"].clone()
    };
    assert_eq!(kind(80, json!({})), "invalid_params");
    assert_eq!(kind(80, json!({"anchor": {"seq": 0}, "visual_row": 3})), "invalid_params");
}
