//! What the tests of `terminal.history.*` share: calls that must succeed and paging over every row of a terminal.

use super::*;
use serde_json::{Value, json};

/// A call that must succeed: its result.
pub fn call(c: &mut Conn, method: &str, params: Value) -> Value {
    let reply = c.call(1, method, params);
    assert!(reply.get("error").is_none(), "{method}: {reply}");
    reply["result"].clone()
}

pub fn fetch(c: &mut Conn, t: &str, cols: u16, target: Value) -> Value {
    call(c, "terminal.history.fetch", json!({"terminal": t, "cols": cols, "rows": 24, "target": target, "limit": 100}))
}

/// The text of a row of a page.
pub fn row_text(row: &Value) -> String {
    row["runs"].as_array().unwrap().iter().map(|r| r["text"].as_str().unwrap()).collect()
}

/// Every row there is, oldest first, found by paging back from the newest: its anchor and its text.
pub fn all_rows(c: &mut Conn, t: &str, cols: u16) -> Vec<(Value, String)> {
    let mut rows = Vec::new();
    let mut page = fetch(c, t, cols, json!({"tail": true}));
    loop {
        let here = page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (json!({"seq": r["seq"], "sub_wrap": r["sub_wrap"]}), row_text(r)));
        rows.splice(0..0, here.collect::<Vec<_>>());
        if page["has_more_before"] != true {
            return rows;
        }
        page = fetch(c, t, cols, json!({"before": page["head_anchor"]}));
    }
}

/// The counts at a width once they are ready: asks again while the core says it is still building.
pub fn counted(c: &mut Conn, t: &str, cols: u16) -> Value {
    let mut result = Value::Null;
    wait_until("the rows to be counted", || {
        result = call(c, "terminal.history.metrics", json!({"terminal": t, "cols": cols, "rows": 24}));
        result["state"] != "building"
    });
    result
}

pub const COUNT_TO_3000: &str = "i=1; while [ $i -le 3000 ]; do echo n$i; i=$((i+1)); done";
