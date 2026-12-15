//! What the tests of the row counts share: a scratch folder, encoded lines and a history filled with them.

use crate::history::{History, Line, Options, Stored, line};
use ghostty_vt::Terminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// A scratch directory under the tests' temp folder, removed when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Scratch {
        Scratch(crate::test_tmp().join(format!("dgrn-metrics-{}", crate::platform::random_hex())))
    }

    /// The terminal's history folder inside the scratch directory.
    pub fn dir(&self) -> PathBuf {
        self.0.join("history").join("t1")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// The line the extractor would store for `text`: painted into a terminal wide enough to hold it in one row, then
/// encoded.
pub fn encoded(text: &str) -> Line {
    let mut screen = Terminal::new(500, 4, 1 << 20);
    screen.write(text.as_bytes());
    line::encode(&[screen.read_row(0).unwrap()])
}

/// The same line, as it reads back from the history.
pub fn stored(seq: u64, text: &str) -> Stored {
    let l = encoded(text);
    Stored {
        seq,
        flags: l.flags,
        display_cols: l.display_cols,
        text: String::from_utf8(l.text).unwrap(),
        style: l.style,
    }
}

/// Segments small enough that a few thousand lines make several.
pub fn small() -> Options {
    Options { segment_bytes: 20_000, ..Options::default() }
}

/// Push lines and wait until they are on disk.
///
/// * `history` - where to push.
/// * `lines` - their texts, each encoded once and pushed as often as it appears.
pub fn push(history: &History, texts: impl IntoIterator<Item = String>) {
    let mut seen: std::collections::HashMap<String, (Vec<u8>, Vec<u8>, u32, u16)> = Default::default();
    for t in texts {
        let (text, style, display_cols, flags) = seen.entry(t.clone()).or_insert_with(|| {
            let l = encoded(&t);
            (l.text, l.style, l.display_cols, l.flags)
        });
        history.push(Line { text: text.clone(), style: style.clone(), display_cols: *display_cols, flags: *flags });
    }
    assert!(history.wait(Duration::from_secs(10)), "lines did not reach the disk");
}

/// A history in the scratch folder holding `count` lines made by `text(n)`.
pub fn filled(scratch: &Scratch, opts: Options, count: usize, text: impl Fn(usize) -> String) -> Arc<History> {
    let history = Arc::new(History::open(&scratch.dir(), opts).unwrap());
    push(&history, (0..count).map(text));
    history
}

/// Lines of every kind the count has to get right: empty, short, long, wide, joined and styled.
pub fn mixed(n: usize) -> String {
    const KINDS: [&str; 9] = [
        "",
        "a short line",
        "ab你好cd啊世ef界 mixed 日本語 text",
        "😀😀😀😀😀😀 emoji ❤️ 1️⃣2️⃣",
        "\x1b[1;31mred bold\x1b[0m and 你好 plain",
        "👨\u{200d}👩\u{200d}👧\u{200d}👦 family 🇯🇵 flag",
        "x",
        "你好啊世界你好啊世界你好啊世界你好啊世界",
        "0123456789abcdefghij0123456789abcdefghij0123456789abcdefghij0123456789abcdefghij",
    ];
    KINDS[n % KINDS.len()].to_string()
}

/// Wait up to five seconds for something a thread does.
pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(std::time::Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
