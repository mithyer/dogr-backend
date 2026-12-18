#![cfg(unix)]
//! `terminal.history.search` on real terminals: exact matches over the disk and the live screen, a range of lines
//! and the cursor that continues it, counts, the refusals, a finished terminal and one on another machine.
mod common;
use common::history::*;
use common::*;
use serde_json::{Value, json};

/// A search that must succeed: its result.
fn search(c: &mut Conn, t: &str, params: Value) -> Value {
    let mut p = json!({"terminal": t});
    p.as_object_mut().unwrap().extend(params.as_object().unwrap().clone());
    call(c, "terminal.history.search", p)
}

/// The kind of error a search must fail with.
fn refused(c: &mut Conn, t: &str, params: Value) -> Value {
    let mut p = json!({"terminal": t});
    p.as_object_mut().unwrap().extend(params.as_object().unwrap().clone());
    c.call(1, "terminal.history.search", p)["error"]["data"]["kind"].clone()
}

/// Where the matches are, newest first, as `(seq, start, end)`: found in the text of the rows (one row to a line at
/// 200 columns) with the standard library, not by the core.
fn expected(rows: &[(Value, String)], needle: &str) -> Vec<(u64, u64, u64)> {
    let needle = needle.to_ascii_lowercase();
    let mut out = Vec::new();
    for (anchor, text) in rows.iter().rev() {
        let seq = anchor["seq"].as_u64().unwrap();
        let mut line: Vec<_> = text
            .to_ascii_lowercase()
            .match_indices(&needle)
            .map(|(i, m)| (seq, i as u64, (i + m.len()) as u64))
            .collect();
        line.reverse();
        out.extend(line);
    }
    out
}

fn spots(result: &Value) -> Vec<(u64, u64, u64)> {
    let items = result["items"].as_array().unwrap();
    items
        .iter()
        .map(|i| (i["seq"].as_u64().unwrap(), i["byte_start"].as_u64().unwrap(), i["byte_end"].as_u64().unwrap()))
        .collect()
}

/// A terminal that printed `n1` to `n3000` and waits: most of its lines are on disk, the last ones on its screen.
fn counting(s: &Session) -> String {
    let t = run(s, &["sh", "-c", &script(s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(s, &t).contains("n3000"));
    t
}

#[test]
fn matches_are_exact_newest_first_over_the_disk_and_the_live_screen() {
    let s = small_memory();
    let t = counting(&s);
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 200);
    let found = search(&mut c, &t, json!({"query": "N29", "limit": 1000}));
    let want = expected(&rows, "n29");
    assert_eq!(want.len(), 111);
    assert_eq!(spots(&found), want);
    assert_eq!((found["done"].clone(), found["scanned_lines"].clone()), (json!(true), json!(rows.len())));
    assert!(found.get("next_before").is_none() && found.get("found").is_none(), "{found}");
    for item in found["items"].as_array().unwrap() {
        let p = item["preview"].as_str().unwrap();
        let (a, b) = (item["preview_start"].as_u64().unwrap() as usize, item["preview_end"].as_u64().unwrap() as usize);
        assert!(p[a..b].eq_ignore_ascii_case("n29"), "{item}");
    }
}

#[test]
fn a_regular_expression_is_matched_against_each_line_and_a_bad_one_is_refused() {
    let s = small_memory();
    let t = counting(&s);
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 200);
    // The whole line `n1` followed by exactly two more digits ending in 7 or 9, in either case.
    let pattern = r"^N1\d[79]$";
    let re = regex::RegexBuilder::new(pattern).case_insensitive(true).build().unwrap();
    let want: Vec<_> = rows
        .iter()
        .rev()
        .flat_map(|(anchor, text)| {
            re.find_iter(text).map(|m| (anchor["seq"].as_u64().unwrap(), m.start() as u64, m.end() as u64))
        })
        .collect();
    assert_eq!(want.len(), 20);
    let found = search(&mut c, &t, json!({"query": pattern, "regex": true, "limit": 1000}));
    assert_eq!(spots(&found), want);
    // The same text as a literal is something else, and finds nothing.
    assert!(search(&mut c, &t, json!({"query": pattern}))["items"].as_array().unwrap().is_empty());
    // A count of the same expression.
    let count = search(&mut c, &t, json!({"query": pattern, "regex": true, "limit": 0}));
    assert_eq!(count["found"], 20);
    assert_eq!(refused(&mut c, &t, json!({"query": "n1(", "regex": true})), "invalid_params");
    // A literal with the same characters is not an error.
    assert!(search(&mut c, &t, json!({"query": "n1(", "regex": false}))["done"] == true);
}

#[test]
fn windows_of_lines_chained_by_next_before_are_the_whole_list_with_no_gap_or_repeat() {
    let s = small_memory();
    let t = counting(&s);
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 200);
    let (mut got, mut moved, mut windows, mut before) = (Vec::new(), 0, 0, Value::Null);
    loop {
        let mut p = json!({"query": "9", "limit": 25, "scan_lines": 700});
        if !before.is_null() {
            p["before"] = before.clone();
        }
        let page = search(&mut c, &t, p);
        got.extend(spots(&page));
        moved += page["scanned_lines"].as_u64().unwrap();
        windows += 1;
        if page["done"] == true {
            break;
        }
        before = page["next_before"].clone();
        assert!(page["scanned_lines"].as_u64().unwrap() <= 700, "{page}");
    }
    assert_eq!(got, expected(&rows, "9"));
    assert_eq!(moved, rows.len() as u64, "every line was counted once");
    assert!(windows > 5, "the range and the page size split the search: {windows}");
}

#[test]
fn a_count_gives_the_matches_its_scan_saw_and_no_items() {
    let s = small_memory();
    let t = counting(&s);
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 200);
    let all = search(&mut c, &t, json!({"query": "n1", "limit": 0}));
    assert_eq!(all["found"], expected(&rows, "n1").len());
    assert_eq!(all["items"], json!([]));
    // A range counts its own lines only: the newest 100.
    let newest = search(&mut c, &t, json!({"query": "n1", "limit": 0, "scan_lines": 100}));
    let last = rows.len() - 100;
    assert_eq!(newest["found"], expected(&rows[last..], "n1").len());
    assert_eq!((newest["scanned_lines"].clone(), newest["done"].clone()), (json!(100), json!(false)));
}

#[test]
fn a_finished_terminal_is_searched_too() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", "echo hello Needle; echo bye"]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    let found = search(&mut s.connect(), &t, json!({"query": "needle"}));
    assert_eq!(found["items"][0]["preview"], "hello Needle", "{found}");
}

#[test]
fn what_cannot_be_searched_is_refused_with_its_kind() {
    let s = small_memory();
    let t = run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    assert_eq!(refused(&mut c, &t, json!({"query": ""})), "invalid_params");
    assert_eq!(refused(&mut c, &t, json!({"query": "x", "scan_lines": 0})), "invalid_params");
    assert_eq!(refused(&mut c, &t, json!({"query": "x".repeat(2000)})), "invalid_params");
    assert_eq!(refused(&mut c, "t999", json!({"query": "x"})), "not_found");
    let off = small_memory_with("history_disk_mb = 0\n");
    let t = run(&off, &["sleep", "100"]);
    assert_eq!(refused(&mut off.connect(), &t, json!({"query": "x"})), "unavailable");
}

#[test]
fn a_terminal_on_another_machine_is_searched_through_its_route() {
    let rohan = small_memory();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let there = run(&s, &["--on", "rohan", "sh", "-c", "echo remote Line; sleep 100"]);
    wait_until("it printed", || text(&s, &there).contains("remote Line"));
    let found = search(&mut s.connect(), &there, json!({"query": "LINE"}));
    assert_eq!(found["items"][0]["preview"], "remote Line", "{found}");
}

/// A terminal whose history holds about 6 MB of text, so a search that finds nothing takes a while.
fn big(s: &Session) -> String {
    let line = "0123456789".repeat(8);
    let t = run(s, &["sh", "-c", &format!("yes {line} | head -n 80000; echo finished-printing; sleep 100")]);
    wait_until_for("it printed it all", std::time::Duration::from_secs(60), || {
        text(s, &t).contains("finished-printing")
    });
    t
}

#[test]
fn a_cancelled_search_stops_between_two_reads_and_leaves_the_core_free() {
    let s = small_memory();
    let t = big(&s);
    let mut c = s.connect();
    // How long the whole search takes here, so the cancel is sent while it is well under way in any build.
    let start = std::time::Instant::now();
    let whole = search(&mut c, &t, json!({"query": "zzzz", "limit": 1}));
    let took = start.elapsed();
    assert_eq!(whole["done"], true, "{whole}");
    let mut caller = common::framed::Framed::open(&s);
    let asked = json!({"jsonrpc": "2.0", "id": 42, "method": "terminal.history.search",
        "params": {"terminal": t, "query": "zzzz"}});
    caller.send(0, dogr_backend::wire::DATA, asked.to_string().as_bytes());
    std::thread::sleep((took / 10).max(std::time::Duration::from_millis(1)));
    let cancel = json!({"jsonrpc": "2.0", "method": "$/cancelRequest", "params": {"id": 42}});
    caller.send(0, dogr_backend::wire::DATA, cancel.to_string().as_bytes());
    let reply = loop {
        let (channel, kind, payload) = caller.read(std::time::Duration::from_secs(10)).expect("the search answered");
        if channel == 0 && kind == dogr_backend::wire::DATA {
            let reply: Value = serde_json::from_slice(&payload).unwrap();
            if reply["id"] == 42 {
                break reply;
            }
        }
    };
    // Not a result: the scan ended before it was done.
    assert_eq!(reply["error"]["data"]["kind"], "cancelled", "{reply}");
    // The core answers at once, and the terminal can be searched again.
    let again = search(&mut c, &t, json!({"query": "zzzz", "limit": 1, "scan_lines": 10}));
    assert_eq!(again["scanned_lines"], 10);
}

/// A terminal whose 600 lines wrap at any width: `n<i>`, `i % 90` x's, a marker, two wide characters, the marker
/// again.
fn wrapping(s: &Session) -> String {
    let awk = r#"awk 'BEGIN { for (i = 1; i <= 600; i++) { x = ""; for (j = 0; j < i % 90; j++) x = x "x"; print "n" i " " x " NEEDLE 你好 needle" } }'"#;
    let t = run(s, &["sh", "-c", &script(s, &format!("{awk}; w go"))]);
    wait_until("the last line", || text(s, &t).contains("n600 "));
    t
}

/// The wrapped row of `seq` that holds its byte `at`, found in the rows the viewer is shown.
fn row_holding(rows: &[(Value, String)], seq: u64, at: u64) -> Value {
    let mut upto = 0;
    for (anchor, text) in rows.iter().filter(|(a, _)| a["seq"] == seq) {
        upto += text.len() as u64;
        if at < upto {
            return anchor["sub_wrap"].clone();
        }
    }
    panic!("byte {at} of line {seq} is in no row");
}

#[test]
fn matches_say_their_row_in_the_scrollbar_and_the_wrapped_row_they_start_in() {
    let s = small_memory();
    let t = wrapping(&s);
    let mut c = s.connect();
    let plain = search(&mut c, &t, json!({"query": "needle", "limit": 3}));
    assert!(plain["items"][0].get("sub_wrap").is_none() && plain["items"][0].get("visual_row").is_none(), "{plain}");
    for cols in [12u16, 80] {
        let rows = all_rows(&mut c, &t, cols);
        // The width is not counted: the wrapped row is told, the scrollbar row is not, and the search does not start
        // the count (a while later it is still not there).
        let cold = search(&mut c, &t, json!({"query": "needle", "cols": cols, "limit": 1000}));
        for item in cold["items"].as_array().unwrap() {
            let (seq, at) = (item["seq"].as_u64().unwrap(), item["byte_start"].as_u64().unwrap());
            assert_eq!(item["sub_wrap"], row_holding(&rows, seq, at), "{cols} columns: {item}");
            assert!(item.get("visual_row").is_none(), "{cols} columns: {item}");
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        let later = search(&mut c, &t, json!({"query": "needle", "cols": cols, "limit": 1}));
        assert!(later["items"][0].get("visual_row").is_none(), "{cols} columns: {later}");
        // Counted: every match also has its row in the scrollbar's numbering, over the disk and the live screen.
        counted(&mut c, &t, cols);
        let (mut seen, mut before) = (0, Value::Null);
        loop {
            let mut p = json!({"query": "needle", "cols": cols, "limit": 1000});
            if !before.is_null() {
                p["before"] = before.clone();
            }
            let page = search(&mut c, &t, p);
            for item in page["items"].as_array().unwrap() {
                let (seq, at) = (item["seq"].as_u64().unwrap(), item["byte_start"].as_u64().unwrap());
                let sub_wrap = row_holding(&rows, seq, at);
                assert_eq!(item["sub_wrap"], sub_wrap, "{cols} columns: {item}");
                let anchor = json!({"seq": seq, "sub_wrap": sub_wrap});
                let row = rows.iter().position(|(a, _)| *a == anchor).unwrap();
                assert_eq!(item["visual_row"], row, "{cols} columns: {item}");
                seen += 1;
            }
            if page["done"] == true {
                break;
            }
            before = page["next_before"].clone();
        }
        assert_eq!(seen, 1200, "two a line, at {cols} columns");
    }
    assert_eq!(refused(&mut c, &t, json!({"query": "needle", "cols": 0})), "invalid_params");
}
