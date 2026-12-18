#![cfg(unix)]
//! The `history` event of `events.subscribe`: sent to a subscriber that asked for it when the stored lines of a
//! terminal moved, a few times a second at most, and to nobody else.
mod common;
use common::history::*;
use common::*;
use serde_json::{Value, json};
use std::io::BufRead;
use std::time::{Duration, Instant};

/// The next message of a plain subscriber, or `None` when none came within `wait`.
fn message(c: &mut Conn, wait: Duration) -> Option<Value> {
    c.reader.get_ref().set_read_timeout(Some(wait)).unwrap();
    let mut line = String::new();
    c.reader.read_line(&mut line).ok().filter(|n| *n > 0)?;
    Some(serde_json::from_str(&line).unwrap())
}

/// The next `history` event: when it came, and its two bounds.
fn history_event(c: &mut Conn, wait: Duration) -> Option<(Instant, (u64, u64))> {
    loop {
        let m = message(c, wait)?;
        if m["method"] == "event" && m["params"]["type"] == "history" {
            let data = &m["params"]["data"];
            return Some((Instant::now(), (data["base_seq"].as_u64()?, data["live_start_seq"].as_u64()?)));
        }
    }
}

// TEST target for events.rs[announce_histories] and runtime/histories.rs[announce_histories_often]
#[test]
fn a_history_subscriber_hears_the_lines_move_a_few_times_a_second_and_nobody_else_does() {
    let s = small_memory();
    s.json(&["server", "start"]);
    let (mut asked, mut plain) = (s.connect(), s.connect());
    asked.call(1, "events.subscribe", json!({"history": true}));
    plain.call(1, "events.subscribe", json!({}));
    // 80 lines, one every 30 ms or so: the first 24 stay on the screen, each one after that is stored.
    let body = "w a; i=1; while [ $i -le 80 ]; do echo n$i; sleep 0.03; i=$((i+1)); done; w go";
    let t = run(&s, &["sh", "-c", &script(&s, body)]);
    touch(&s, "a");

    let first = history_event(&mut asked, Duration::from_secs(10)).expect("no history event while lines were stored");
    let mut events = vec![first];
    while let Some(next) = history_event(&mut asked, Duration::from_secs(1)) {
        events.push(next);
    }
    assert!(events.len() >= 3, "{events:?}");
    for pair in events.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= Duration::from_millis(150), "two events came close together: {events:?}");
        assert!(pair[0].1 != pair[1].1, "an event said nothing moved: {events:?}");
    }
    // Nothing is lost: the last event is where the lines ended.
    let mut c = s.connect();
    wait_until("the last line", || text(&s, &t).contains("n80"));
    let end = fetch(&mut c, &t, 80, json!({"tail": true}))["live_start_seq"].as_u64().unwrap();
    assert_eq!(events.last().unwrap().1.1, end, "{events:?}");

    // The subscriber that did not ask was listening all along, and was told of the terminal, but never of this.
    let (mut heard, mut history) = (0, 0);
    while let Some(m) = message(&mut plain, Duration::from_millis(300)) {
        heard += 1;
        history += usize::from(m["params"]["type"] == "history");
    }
    assert!(heard > 0 && history == 0, "{heard} events, {history} of them about history");
}

// TEST target for api/features.rs[FEATURES]
#[test]
fn the_core_says_it_pages_history() {
    let s = small_memory();
    s.json(&["server", "start"]);
    let hello = s.connect().call(1, "hello", json!({}));
    let features = hello["result"]["features"].as_array().unwrap();
    assert!(features.contains(&json!("paged_history")), "{hello}");
    assert!(features.contains(&json!("history_fetch_options")), "max_bytes and plain on a fetch: {hello}");
    assert!(features.contains(&json!("regex_search")), "regex on a search: {hello}");
    // A test core is a plain binary, not the Dogr Backend app: it watches no macOS question, so it must not say it does.
    assert!(!features.contains(&json!("folder_access")), "a plain binary reports no folder question: {hello}");
}
