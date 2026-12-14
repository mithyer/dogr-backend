//! `explicit_size_claim`: a viewer that asks for it never gains the terminal's
//! size by attaching, focusing or resizing. It takes it by typing or by a CLAIM
//! frame. Viewers that do not ask keep the old rules (tests/m2.rs).
#![cfg(unix)]

mod common;

use common::framed::Viewer;
use common::*;
use dogr_backend::wire;
use serde_json::json;
use std::time::Duration;

/// Attach parameters of a viewer that asks for explicit size claims.
fn explicit(resumed: bool) -> serde_json::Value {
    json!({"size_control": true, "explicit_size_claim": true, "resumed": resumed})
}

fn size(s: &Session, t: &str) -> (u64, u64) {
    let r = get(s, t);
    (r["cols"].as_u64().unwrap(), r["rows"].as_u64().unwrap())
}

/// A leader at 100x30 and a follower that wants 45x15, both on `t`.
fn pair(s: &Session, t: &str) -> (Viewer, Viewer) {
    let mut leader = Viewer::attach(s, t, 100, 30, explicit(false));
    leader.shows("ready");
    assert_eq!(leader.leads, Some(true), "the first viewer leads");
    // Not resumed: the old rule would take control here. An explicit viewer does not.
    let mut follower = Viewer::attach(s, t, 45, 15, explicit(false));
    follower.shows("ready");
    (leader, follower)
}

#[test]
fn attaching_focusing_and_resizing_leave_the_size_to_the_leader() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "printf ready; exec sleep 100"]);
    let (mut leader, mut follower) = pair(&s, &t);
    assert_eq!((follower.leads, follower.screen.size()), (Some(false), (100, 30)), "attach");

    follower.conn.send(follower.channel, wire::FOCUS, &[1]);
    follower.conn.send(follower.channel, wire::RESIZE, &[50, 0, 16, 0]);
    follower.conn.send(follower.channel, wire::FACTS, br#"{"size":{"cols":60,"rows":18}}"#);
    follower.conn.call("terminal.get", json!({"terminal": t}));
    assert_eq!(size(&s, &t), (100, 30), "focus, resize and facts from a follower");
    assert_eq!(follower.leads, Some(false));
    leader.drain(Duration::from_millis(100));
    assert_eq!(leader.leads, Some(true), "the leader was never told to step down");
}

#[test]
fn typing_and_the_claim_frame_take_the_size() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "printf ready; exec sleep 100"]);
    let (mut leader, mut follower) = pair(&s, &t);

    follower.typed(b"x");
    follower.until("typing claimed its grid", |v| v.leads == Some(true) && v.screen.size() == (45, 15));
    leader.until("the old leader follows", |v| v.leads == Some(false) && v.screen.size() == (45, 15));

    // A background layout change is kept for later; it moves nothing now.
    leader.conn.send(leader.channel, wire::FACTS, br#"{"size":{"cols":90,"rows":20}}"#);
    leader.conn.call("terminal.get", json!({"terminal": t}));
    assert_eq!(size(&s, &t), (45, 15));
    leader.conn.send(leader.channel, wire::CLAIM, &[]);
    leader.until("claimed with the grid it last reported", |v| v.leads == Some(true) && v.screen.size() == (90, 20));
    follower.until("the new follower", |v| v.leads == Some(false) && v.screen.size() == (90, 20));
}

#[test]
fn focus_still_reaches_programs_that_ask_for_it() {
    let s = Session::new();
    let received = s.root.join("input");
    let program = format!("stty raw -echo; printf '\\033[?1004hready'; cat > {}", received.display());
    let t = run(&s, &["sh", "-c", &program]);
    let (_leader, mut follower) = pair(&s, &t);
    follower.conn.send(follower.channel, wire::FOCUS, &[1]);
    follower.conn.send(follower.channel, wire::FOCUS, &[0]);
    wait_until("focus reports", || std::fs::read(&received).is_ok_and(|bytes| bytes == b"\x1b[I\x1b[O"));
    assert_eq!(size(&s, &t), (100, 30));
}

#[test]
fn only_a_negotiated_viewer_can_ask_and_the_core_says_what_it_did() {
    let s = Session::new();
    let t = run(&s, &["sh", "-c", "printf ready; exec sleep 100"]);
    let mut conn = common::framed::Framed::open(&s);
    for (params, honored) in [
        (json!({"size_control": true, "explicit_size_claim": true}), true),
        (json!({"size_control": true}), false),
        (json!({"explicit_size_claim": true}), false),
    ] {
        let mut all = json!({"terminal": t, "cols": 80, "rows": 24});
        all.as_object_mut().unwrap().extend(params.as_object().unwrap().clone());
        let reply = conn.call("terminal.attach", all);
        assert_eq!(reply["result"]["explicit_size_claim"], honored, "{reply}");
    }
    let hello = s.connect().call(1, "hello", json!({}));
    assert!(hello["result"]["features"].as_array().unwrap().contains(&json!("explicit_size_claim")), "{hello}");
}

#[test]
fn the_same_rules_hold_across_a_relay_and_after_the_line_comes_back() {
    let end = Session::new();
    let mut front = Session::new();
    front.env.push(fake_ssh(&front, &[("end", &end)]));
    front.json(&["machine", "add", "end"]);
    let t = run(&end, &["sh", "-c", "printf ready; exec sleep 100"]);
    let address = format!("end/{t}");
    let mut local = Viewer::attach(&end, &t, 80, 24, explicit(false));
    local.shows("ready");
    let mut remote = Viewer::attach(&front, &address, 50, 15, explicit(true));
    remote.shows("ready");
    assert_eq!((remote.leads, remote.screen.size()), (Some(false), (80, 24)));

    remote.conn.send(remote.channel, wire::FOCUS, &[1]);
    remote.conn.send(remote.channel, wire::RESIZE, &[50, 0, 16, 0]);
    remote.conn.call("terminal.get", json!({"terminal": address}));
    assert_eq!(size(&end, &t), (80, 24), "focus and resize do not travel as a claim");

    remote.conn.send(remote.channel, wire::CLAIM, &[]);
    remote.until("the claim crossed the relay", |v| v.leads == Some(true) && v.screen.size() == (50, 16));
    local.until("the local viewer follows", |v| v.leads == Some(false) && v.screen.size() == (50, 16));

    // The leader typed last. When the core there restarts and the line returns, it is still the leader.
    remote.typed(b"x");
    end.json(&["server", "restart"]);
    remote.raw.clear();
    remote.until("recovery paint", |v| v.raw.windows(5).any(|w| w == b"ready"));
    remote.until("leadership comes back with the line", |v| v.leads == Some(true) && v.screen.size() == (50, 16));
}
