#![cfg(unix)]
//! `terminal.history.fetch` and `terminal.history.copy` on real terminals: pages that cover the stored lines and the
//! live screen once each, rows that keep their colors and links, anchors that outlive eviction, and a copy across the
//! seam between what is on disk and what is on the screen.
mod common;
use common::history::*;
use common::*;
use serde_json::{Value, json};

/// The numbers `n<k>` in the rows' text, in order.
fn numbers(rows: &[(Value, String)]) -> Vec<u32> {
    rows.iter().filter_map(|(_, text)| text.strip_prefix('n')?.parse().ok()).collect()
}

#[test]
fn pages_back_and_forward_cover_the_disk_the_buffer_and_the_screen_once_each() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(&s, &t).contains("n3000"));
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 80);
    assert_eq!(numbers(&rows), (1..=3000).collect::<Vec<_>>(), "backwards: each line once, in order");
    let newest = fetch(&mut c, &t, 80, json!({"tail": true}));
    let live_start = newest["live_start_seq"].as_u64().unwrap();
    assert!(live_start > 2000, "the screen's own memory holds a few hundred lines: {live_start}");
    assert!(newest["rows"].as_array().unwrap().iter().any(|r| r["seq"].as_u64().unwrap() >= live_start), "live rows");
    assert_eq!((newest["has_more_after"].clone(), newest["clamped"].clone()), (json!(false), json!(false)));

    // Without a `limit` a page is as tall as the viewer; a huge one is cut at 512 rows.
    let sized = |c: &mut Conn, limit: Value| {
        let params = json!({"terminal": t, "cols": 80, "rows": 7, "target": {"tail": true}, "limit": limit});
        call(c, "terminal.history.fetch", params)["rows"].as_array().unwrap().len()
    };
    assert_eq!((sized(&mut c, json!(null)), sized(&mut c, json!(0)), sized(&mut c, json!(100_000))), (7, 7, 512));

    // Forwards from the oldest row: the same rows, none twice.
    let mut forward = vec![rows[0].1.clone()];
    let mut page = fetch(&mut c, &t, 80, json!({"after": rows[0].0}));
    loop {
        forward.extend(page["rows"].as_array().unwrap().iter().map(row_text));
        if page["has_more_after"] != true {
            break;
        }
        page = fetch(&mut c, &t, 80, json!({"after": page["tail_anchor"]}));
    }
    assert_eq!(forward, rows.iter().map(|r| r.1.clone()).collect::<Vec<_>>());
    // Around a row far back: a page with that row in it.
    let page = fetch(&mut c, &t, 80, json!({"around": {"anchor": rows[1000].0}}));
    assert!(page["rows"].as_array().unwrap().iter().any(|r| row_text(r) == rows[1000].1), "{page}");
}

#[test]
fn a_narrower_viewer_gets_the_same_text_in_more_rows_of_one_line() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(&s, &t).contains("n3000"));
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 3);
    // `n2999` is two rows at 3 columns (`n29`, `99`): the first wraps into the second.
    let at = rows.windows(2).position(|w| w[0].1 == "n29" && w[1].1 == "99").unwrap();
    assert_eq!(rows[at].0["seq"], rows[at + 1].0["seq"]);
    assert_eq!((rows[at].0["sub_wrap"].clone(), rows[at + 1].0["sub_wrap"].clone()), (json!(0), json!(1)));
    let page = fetch(&mut c, &t, 3, json!({"around": {"anchor": rows[at].0}}));
    let row = page["rows"].as_array().unwrap().iter().find(|r| row_text(r) == "n29").unwrap();
    assert_eq!((row["wrapped_next"].clone(), row["cells"].clone()), (json!(true), json!(3)));
}

#[test]
fn colors_and_links_come_back_from_the_disk_and_from_the_screen() {
    let s = small_memory();
    let styled = "printf '\\033[38;2;152;195;121mgreen\\033[0m \\033[4:3;58;5;1mcurly\\033[0m \\033]8;;http://x.test/a\\007link\\033]8;;\\007\\n'";
    let body = format!("{styled}; {COUNT_TO_3000}; {styled}; w go");
    let t = run(&s, &["sh", "-c", &script(&s, &body)]);
    wait_until("the end", || text(&s, &t).contains("link"));
    let mut c = s.connect();
    let pages = [fetch(&mut c, &t, 80, json!({"tail": true}))];
    // The first copy of the line was stored long ago; the second is on the screen.
    let oldest = all_rows(&mut c, &t, 80)[0].0.clone();
    let stored = fetch(&mut c, &t, 80, json!({"around": {"anchor": oldest}}));
    for page in [&stored, &pages[0]] {
        let row =
            page["rows"].as_array().unwrap().iter().find(|r| row_text(r) == "green curly link").expect("the line");
        let style = |run: usize| page["styles"][row["runs"][run]["s"].as_u64().unwrap() as usize].clone();
        assert_eq!(style(0)["fg"], json!({"rgb": [152, 195, 121]}));
        assert_eq!(style(2)["uc"], json!({"ansi": 1}));
        assert_eq!(style(2)["flags"].as_u64().unwrap() >> 8, 3, "curly underline");
        assert_eq!(style(1)["fg"], "default");
        assert_eq!(row["runs"][4]["text"], "link");
        assert_eq!(page["links"][row["runs"][4]["l"].as_u64().unwrap() as usize], "http://x.test/a");
        assert!(row["runs"][1].get("l").is_none());
    }
    assert!(pages[0]["live_start_seq"].as_u64().unwrap() > 0);
}

/// A fetch of 100 rows at most, with the options of `extra` (`max_bytes`, `plain`) added to its params.
fn fetch_with(c: &mut Conn, t: &str, target: Value, extra: Value) -> Value {
    let mut params = json!({"terminal": t, "cols": 80, "rows": 24, "target": target, "limit": 100});
    params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    call(c, "terminal.history.fetch", params)
}

/// What a page costs as `max_bytes` counts it: 64 a row, 48 a run, the text and a link's text for each run that has it.
fn cost(page: &Value) -> usize {
    let links = |run: &Value| run["l"].as_u64().map_or(0, |l| page["links"][l as usize].as_str().unwrap().len());
    let rows = page["rows"].as_array().unwrap();
    let runs = rows.iter().flat_map(|r| r["runs"].as_array().unwrap());
    64 * rows.len() + runs.map(|run| 48 + run["text"].as_str().unwrap().len() + links(run)).sum::<usize>()
}

// TEST target for api/history.rs[fetch_page]
#[test]
fn pages_cut_to_a_cost_still_cover_every_line_once_and_keep_the_row_asked_for() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(&s, &t).contains("n3000"));
    let mut c = s.connect();
    let all = all_rows(&mut c, &t, 80);

    // Backwards from the newest, 3,000 bytes a page: about 25 rows instead of 100, and each line once, in order.
    let (mut texts, mut pages) = (Vec::new(), 0);
    let mut page = fetch_with(&mut c, &t, json!({"tail": true}), json!({"max_bytes": 3000}));
    loop {
        pages += 1;
        let rows = page["rows"].as_array().unwrap();
        assert!(cost(&page) <= 3000 && !rows.is_empty(), "{} rows cost {}", rows.len(), cost(&page));
        texts.splice(0..0, rows.iter().map(row_text));
        if page["has_more_before"] != true {
            break;
        }
        let before = page["head_anchor"].clone();
        page = fetch_with(&mut c, &t, json!({"before": before}), json!({"max_bytes": 3000}));
    }
    assert!(pages > 100, "{pages} pages: a page of 100 rows is cut well below that");
    assert_eq!(texts, all.iter().map(|r| r.1.clone()).collect::<Vec<_>>());

    // Forwards from the oldest row, the same.
    let mut forward = vec![all[0].1.clone()];
    let mut page = fetch_with(&mut c, &t, json!({"after": all[0].0}), json!({"max_bytes": 3000}));
    loop {
        assert!(cost(&page) <= 3000);
        forward.extend(page["rows"].as_array().unwrap().iter().map(row_text));
        if page["has_more_after"] != true {
            break;
        }
        let after = page["tail_anchor"].clone();
        page = fetch_with(&mut c, &t, json!({"after": after}), json!({"max_bytes": 3000}));
    }
    assert_eq!(forward, texts);

    // A page around a row stays around it, and says both sides go on.
    let around = fetch_with(&mut c, &t, json!({"around": {"anchor": all[1000].0}}), json!({"max_bytes": 700}));
    let rows = around["rows"].as_array().unwrap();
    let at = rows.iter().position(|r| row_text(r) == all[1000].1).expect("the row asked for");
    assert!(rows.len() < 10 && at > 0 && at + 1 < rows.len(), "{} rows, the one asked for is {at}", rows.len());
    assert_eq!((around["has_more_before"].clone(), around["has_more_after"].clone()), (json!(true), json!(true)));

    // One row is always sent, however little is allowed.
    let one = fetch_with(&mut c, &t, json!({"tail": true}), json!({"max_bytes": 1}));
    assert_eq!((one["rows"].as_array().unwrap().len(), one["has_more_before"].clone()), (1, json!(true)));
}

// TEST target for api/history_wire.rs[encode]
#[test]
fn a_plain_page_has_the_same_text_with_no_styles_and_no_links() {
    let s = small_memory();
    let styled = "printf '\\033[38;2;152;195;121mgreen\\033[0m \\033[4:3;58;5;1mcurly\\033[0m \\033]8;;http://x.test/a\\007link\\033]8;;\\007\\n'";
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{styled}; w go"))]);
    wait_until("the line", || text(&s, &t).contains("link"));
    let mut c = s.connect();
    let colored = fetch_with(&mut c, &t, json!({"tail": true}), json!({}));
    let plain = fetch_with(&mut c, &t, json!({"tail": true}), json!({"plain": true}));
    let texts = |page: &Value| page["rows"].as_array().unwrap().iter().map(row_text).collect::<Vec<_>>();
    assert_eq!(texts(&plain), texts(&colored));
    assert!(texts(&plain).contains(&"green curly link".to_string()));
    // The colored page has the line's styles and its link; the plain one has neither, and a run for each row.
    assert!(colored["styles"].as_array().unwrap().len() > 1 && !colored["links"].as_array().unwrap().is_empty());
    assert_eq!(plain["styles"].as_array().unwrap().len(), 1);
    assert!(plain["links"].as_array().unwrap().is_empty());
    for row in plain["rows"].as_array().unwrap() {
        let runs = row["runs"].as_array().unwrap();
        assert!(runs.len() <= 1 && runs.iter().all(|r| r["s"] == 0 && r.get("l").is_none()), "{row}");
    }
    // The same option on the cost: the plain page costs less than the colored one for the same budget.
    assert!(cost(&plain) < cost(&colored), "{} and {}", cost(&plain), cost(&colored));
}

/// The schema says what the core refuses: `max_bytes: 0` is `invalid_params`, so a client built from the schema must
/// read a lowest value of 1 there and never offer 0.
// TEST target for api/history_types.rs[HistoryFetchParams]
#[test]
fn the_schema_says_a_budget_is_at_least_one_byte() {
    let doc = dogr_backend::api::openrpc();
    let fetch = doc["methods"].as_array().unwrap().iter().find(|m| m["name"] == "terminal.history.fetch").unwrap();
    let budget = fetch["params"].as_array().unwrap().iter().find(|p| p["name"] == "max_bytes").unwrap();
    assert_eq!(budget["schema"]["minimum"], 1, "{budget}");
}

#[test]
fn an_anchor_that_was_evicted_gives_the_oldest_rows_and_says_so() {
    let s = small_memory_with("history_disk_mb = 1\n");
    let t = run(&s, &["sh", "-c", &script(&s, "seq 1 150000 | sed 's/^/n/'; echo printed; w go")]);
    let mut c = s.connect();
    wait_until_for("the oldest lines to be evicted", std::time::Duration::from_secs(30), || {
        let page = fetch(&mut c, &t, 80, json!({"after": {"seq": 0}}));
        page["clamped"] == true
    });
    let page = fetch(&mut c, &t, 80, json!({"after": {"seq": 0}}));
    let first = page["rows"][0]["seq"].as_u64().unwrap();
    assert!(first > 0 && page["has_more_before"] == false, "{first}");
    assert_eq!(page["rows"].as_array().unwrap().len(), 100);
    let before = fetch(&mut c, &t, 80, json!({"before": {"seq": 0}}));
    assert_eq!((before["rows"].as_array().unwrap().len(), before["clamped"].clone()), (0, json!(true)));
    let later = fetch(&mut c, &t, 80, json!({"after": {"seq": first + 5}}));
    assert_eq!((later["clamped"].clone(), later["rows"][0]["seq"].clone()), (json!(false), json!(first + 6)));
}

#[test]
fn a_copy_reads_across_the_disk_and_the_screen_and_joins_wrapped_rows() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", &script(&s, &format!("{COUNT_TO_3000}; w go"))]);
    wait_until("the last line", || text(&s, &t).contains("n3000"));
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 80);
    let anchor = |n: u32| rows.iter().find(|r| r.1 == format!("n{n}")).unwrap().0.clone();
    let copy = |c: &mut Conn, cols: u16, a: Value, ac: u16, b: Value, bc: u16| {
        let params =
            json!({"terminal": t, "cols": cols, "start_anchor": a, "start_col": ac, "end_anchor": b, "end_col": bc});
        call(c, "terminal.history.copy", params)["text"].as_str().unwrap().to_string()
    };
    let everything = (1..=3000).map(|n| format!("n{n}")).collect::<Vec<_>>().join("\n");
    assert_eq!(copy(&mut c, 80, anchor(1), 0, anchor(3000), 200), everything);
    assert_eq!(
        copy(&mut c, 80, anchor(3000), 1, anchor(2998), 1),
        "2998\nn2999\nn3",
        "an end before the start is swapped"
    );
    // At 4 columns `n3000` is two rows (`n300`, `0`) of one line: they join.
    let (a, mut b) = (json!({"seq": anchor(2998)["seq"], "sub_wrap": 0}), anchor(3000));
    b["sub_wrap"] = json!(1);
    assert_eq!(copy(&mut c, 4, a, 0, b, 0), "n2998\nn2999\nn3000");
}

#[test]
fn a_cleared_scrollback_is_not_brought_back_by_a_page() {
    let s = small_memory();
    let body = "i=1; while [ $i -le 500 ]; do echo n$i; i=$((i+1)); done; printf '\\033[3J'; echo after-clear; w go";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    wait_until("after the clear", || text(&s, &t).contains("after-clear"));
    let rows = all_rows(&mut s.connect(), &t, 80);
    assert!(numbers(&rows).len() < 100, "what the program erased stays erased: {} lines", numbers(&rows).len());
    assert!(rows.iter().any(|r| r.1 == "after-clear"));
}

#[test]
fn a_finished_terminal_can_be_fetched_and_a_turned_off_history_says_unavailable() {
    let s = small_memory();
    let t = run(&s, &["sh", "-c", "echo hello; echo bye"]);
    wait_until("finished", || get(&s, &t)["state"] == "finished");
    let mut c = s.connect();
    let rows = all_rows(&mut c, &t, 80);
    let texts: Vec<_> = rows.iter().map(|r| r.1.as_str()).filter(|t| !t.is_empty()).collect();
    assert_eq!(texts, ["hello", "bye"]);
    // Asking again after the first call closed it works the same.
    assert_eq!(all_rows(&mut c, &t, 80).len(), rows.len());

    let off = small_memory_with("history_disk_mb = 0\n");
    let t = run(&off, &["sleep", "100"]);
    let reply = off.connect().call(
        1,
        "terminal.history.fetch",
        json!({"terminal": t, "cols": 80, "rows": 24, "target": {"tail": true}}),
    );
    assert_eq!(reply["error"]["data"]["kind"], "unavailable", "{reply}");
}

#[test]
fn a_call_that_names_no_rows_or_two_kinds_or_no_width_is_refused() {
    let s = small_memory();
    let t = run(&s, &["sleep", "100"]);
    let mut c = s.connect();
    let kind =
        |c: &mut Conn, params: Value| c.call(1, "terminal.history.fetch", params)["error"]["data"]["kind"].clone();
    let with = |cols: u16, target: Value| json!({"terminal": t, "cols": cols, "rows": 24, "target": target});
    assert_eq!(kind(&mut c, with(80, json!({}))), "invalid_params");
    assert_eq!(kind(&mut c, with(80, json!({"tail": true, "after": {"seq": 0}}))), "invalid_params");
    assert_eq!(kind(&mut c, with(80, json!({"before": {"seq": 0}, "scroll_up": 3}))), "invalid_params");
    assert_eq!(kind(&mut c, with(0, json!({"tail": true}))), "invalid_params");
    let mut empty_budget = with(80, json!({"tail": true}));
    empty_budget["max_bytes"] = json!(0);
    assert_eq!(kind(&mut c, empty_budget), "invalid_params", "a budget of nothing");
    assert_eq!(
        kind(&mut c, json!({"terminal": "t999", "cols": 80, "rows": 24, "target": {"tail": true}})),
        "not_found"
    );
    let copy = json!({"terminal": t, "cols": 0, "start_anchor": {"seq": 0}, "start_col": 0, "end_anchor": {"seq": 0}, "end_col": 0});
    assert_eq!(c.call(1, "terminal.history.copy", copy)["error"]["data"]["kind"], "invalid_params");
}

#[test]
fn a_terminal_on_another_machine_is_fetched_and_copied_through_its_route() {
    let rohan = small_memory();
    let mut s = Session::new();
    s.env.push(fake_ssh(&s, &[("rohan", &rohan)]));
    s.json(&["machine", "add", "rohan"]);
    let there = run(&s, &["--on", "rohan", "sh", "-c", "echo remote-line; sleep 100"]);
    assert!(there.starts_with("rohan/"), "{there}");
    wait_until("it printed", || text(&s, &there).contains("remote-line"));
    let mut c = s.connect();
    let rows = all_rows(&mut c, &there, 80);
    let at = rows.iter().find(|r| r.1 == "remote-line").expect("the line, fetched from rohan");
    let params =
        json!({"terminal": there, "cols": 80, "start_anchor": at.0, "start_col": 2, "end_anchor": at.0, "end_col": 5});
    assert_eq!(call(&mut c, "terminal.history.copy", params)["text"], "mote");
    // What rohan says about a terminal it does not have comes back as it is.
    let missing = c.call(
        1,
        "terminal.history.fetch",
        json!({"terminal": "rohan/t999", "cols": 80, "rows": 24, "target": {"tail": true}}),
    );
    assert_eq!(missing["error"]["data"]["kind"], "not_found", "{missing}");
}
