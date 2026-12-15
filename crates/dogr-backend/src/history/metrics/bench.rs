//! What counting the rows of a million lines costs, measured: the numbers `docs/dogr-backend/api.md` 4.3 item 4 and
//! `docs/dogr-backend/rollout.md` 2b record. Ignored, because it writes a few hundred megabytes and takes a minute:
//!
//! `cargo test --release -p dogr-backend --lib -- history::metrics::bench --ignored --nocapture`

use super::fixture::{Scratch, push};
use super::{Answer, Config, INDEX_BYTES, IndexCache};
use crate::history::{History, Options};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Lines in a corpus.
const LINES: usize = 1_000_000;

/// Plain log lines of every length from 10 to 200 columns, none wide.
fn ascii(n: usize) -> String {
    let len = 10 + (n * 37) % 191;
    (0..len).map(|i| char::from(b'a' + ((i + n) % 26) as u8)).collect()
}

/// Lines of mostly wide characters (20 to 80 of them), now and then a few narrow ones, an emoji, a joined emoji.
fn cjk(n: usize) -> String {
    let wide = 20 + (n * 13) % 61;
    let mut line: String = (0..wide).map(|i| char::from_u32(0x4e00 + ((i + n) % 500) as u32).unwrap()).collect();
    match n % 4 {
        0 => line.insert_str(0, "ok "),
        1 => line.push_str(" 😀 done"),
        2 => line.push_str(" 👨\u{200d}👩\u{200d}👧 end"),
        _ => {}
    }
    line
}

/// Open the history in `scratch` with the indexes cached in `cache`.
fn open(scratch: &Scratch, cache: Arc<IndexCache>) -> Arc<History> {
    let metrics = Config { cache, ..Config::default() };
    Arc::new(History::open(&scratch.dir(), Options { metrics, ..Options::default() }).unwrap())
}

/// The time an ask takes until its width is counted, in milliseconds.
fn counted(history: &Arc<History>, cols: u16) -> f64 {
    let start = Instant::now();
    match history.metrics().ask(history, cols, Duration::from_secs(600)) {
        Answer::Ready(_) => start.elapsed().as_secs_f64() * 1000.0,
        _ => panic!("not counted at {cols} columns"),
    }
}

/// The mean time of `asks` asks of a width that is counted already, in milliseconds.
fn cached(history: &Arc<History>, cols: u16, asks: u32) -> f64 {
    let start = Instant::now();
    for _ in 0..asks {
        assert!(matches!(history.metrics().ask(history, cols, Duration::from_secs(1)), Answer::Ready(_)));
    }
    start.elapsed().as_secs_f64() * 1000.0 / f64::from(asks)
}

/// Write a corpus of `LINES` lines, then count it in the three states a width can be asked in.
///
/// * `name` - what the corpus is, for the table.
/// * `text` - the line of number `n`.
fn measure(name: &str, text: fn(usize) -> String) {
    let scratch = Scratch::new();
    // The same few thousand texts over and over: the counting does not care whether lines repeat, the encoding does.
    let distinct: Vec<String> = (0..4096).map(text).collect();
    let cache = IndexCache::new(INDEX_BYTES);
    let history = open(&scratch, cache.clone());
    let wrote = Instant::now();
    push(&history, (0..LINES).map(|n| distinct[n % distinct.len()].clone()));
    let wrote = wrote.elapsed().as_secs_f64();
    let size = |ext: &str| -> u64 {
        let files = std::fs::read_dir(scratch.dir()).unwrap().flatten();
        files.filter(|f| f.path().extension().is_some_and(|e| e == ext)).map(|f| f.metadata().unwrap().len()).sum()
    };
    let (text_mb, style_mb) = (size("text") >> 20, size("style") >> 20);
    eprintln!("{name}: {LINES} lines written in {wrote:.1} s, text {text_mb} MiB, style {style_mb} MiB");

    // Just written: the indexes are not in RAM yet.
    let first = counted(&history, 80);
    let new_width = counted(&history, 100);
    let again = cached(&history, 100, 1000);
    let ram = cache.used();
    eprintln!(
        "{name}, written by this run: first width {first:.0} ms, another width {new_width:.0} ms, asked again {again:.4} ms, index RAM {} KiB",
        ram >> 10
    );
    drop(history);

    // A restarted core, room for every index: the first width reads them from disk.
    let history = open(&scratch, IndexCache::new(INDEX_BYTES));
    let first = counted(&history, 80);
    let new_width = counted(&history, 100);
    eprintln!("{name}, after a restart: first width {first:.0} ms, another width {new_width:.0} ms");
    drop(history);

    // A cache too small for the indexes: every new width finds them evicted and builds them again.
    let history = open(&scratch, IndexCache::new(1 << 20));
    let first = counted(&history, 80);
    let new_width = counted(&history, 100);
    let third = counted(&history, 120);
    eprintln!("{name}, indexes evicted (1 MiB cache): {first:.0} ms, {new_width:.0} ms, {third:.0} ms for a new width");
}

#[test]
#[ignore = "writes a few hundred MB and takes a minute: run it to record the numbers"]
fn counting_a_million_lines() {
    measure("ASCII", ascii);
    measure("CJK", cjk);
}
