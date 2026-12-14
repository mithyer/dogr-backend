use super::*;
use crate::history::{Options, flags};
use crate::relay::Relay;
use std::path::PathBuf;

/// A scratch directory under the tests' temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        Scratch(crate::test_tmp().join(format!("dgrn-tap-{}", crate::platform::random_hex())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// A tap on `screen` over the history in the scratch directory.
fn tap(dir: &Scratch, screen: &mut Screen, start: Start, gap: bool) -> Tap {
    let history = Arc::new(History::open(&dir.0, Options::default()).unwrap());
    Tap::new(history, screen, start, gap).unwrap()
}

fn texts(tap: &Tap) -> Vec<String> {
    let all = tap.history().read(0, usize::MAX).unwrap();
    all.into_iter().map(|l| l.text).collect()
}

#[test]
fn one_huge_write_loses_no_row_even_when_the_scrollback_is_small() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 4, 1 << 14);
    let mut tap = tap(&dir, &mut screen, Start::Top, false);
    let mut relay = Relay::default();
    let output: String = (0..20_000).map(|i| format!("line {i}\r\n")).collect();
    tap.feed(&mut relay, &mut screen, output.as_bytes());
    tap.finish(&mut screen);
    let got = texts(&tap);
    let expected: Vec<String> = (0..20_000).map(|i| format!("line {i}")).collect();
    assert_eq!(got.len(), expected.len());
    assert_eq!(got, expected);
    let stored = tap.history().read(0, usize::MAX).unwrap();
    assert!(stored.iter().all(|l| l.flags & flags::GAP_BEFORE == 0), "no gap");
}

#[test]
fn viewers_get_the_same_bytes_with_a_tap_as_without() {
    let dir = Scratch::new();
    let mut with = Screen::new(20, 4, 1 << 20);
    let mut tap = tap(&dir, &mut with, Start::Top, false);
    let (mut relay_with, mut relay_without) = (Relay::default(), Relay::default());
    let mut without = Screen::new(20, 4, 1 << 20);
    // Escape sequences split anywhere, a query the screen answers, and plain text.
    let input = "plain\r\n\x1b[31mred\x1b[0m\r\n\x1b[6n\x1b]0;title\x07tail\r\n".repeat(200);
    let bytes = input.as_bytes();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for part in bytes.chunks(333) {
        a.extend(tap.feed(&mut relay_with, &mut with, part));
        b.extend(relay_without.feed(&mut without, part));
    }
    assert_eq!(a, b);
    assert_eq!(with.plain_text(), without.plain_text());
}

#[test]
fn finishing_makes_the_screen_lines_readable_and_keeps_them_across_a_reopen() {
    let dir = Scratch::new();
    {
        let mut screen = Screen::new(20, 4, 1 << 20);
        let mut tap = tap(&dir, &mut screen, Start::Top, false);
        let mut relay = Relay::default();
        tap.feed(&mut relay, &mut screen, b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        tap.finish(&mut screen);
        assert_eq!(texts(&tap), ["one", "two", "three", "four", "five"]);
        assert!(tap.history().wait(std::time::Duration::from_secs(5)));
    }
    let mut screen = Screen::new(20, 4, 1 << 20);
    let tap = tap(&dir, &mut screen, Start::Top, true);
    assert_eq!(texts(&tap), ["one", "two", "three", "four", "five"]);
    assert_eq!(tap.history().next_seq(), 5);
}

#[test]
fn the_live_row_is_where_the_unexported_text_starts() {
    let dir = Scratch::new();
    let mut screen = Screen::new(10, 3, 1 << 20);
    let mut tap = tap(&dir, &mut screen, Start::Top, false);
    let mut relay = Relay::default();
    tap.feed(&mut relay, &mut screen, b"a\r\nb\r\nc\r\nd\r\ne");
    // `a` and `b` are in scrollback and exported; `c`, `d` and `e` are on the screen.
    assert_eq!(texts(&tap), ["a", "b"]);
    let row = tap.live_row(&screen).unwrap();
    assert_eq!(screen.plain_text_from(row), "c\nd\ne");
    assert_eq!(tap.history().next_seq(), 2);
}

#[test]
fn origin_exports_the_scrollback_a_screen_already_holds_and_top_does_not() {
    for (start, expected) in [(Start::Origin, vec!["a", "b", "c", "d"]), (Start::Top, vec!["c", "d"])] {
        let dir = Scratch::new();
        let mut screen = Screen::new(10, 2, 1 << 20);
        screen.write(b"a\r\nb\r\nc\r\nd");
        let mut tap = tap(&dir, &mut screen, start, false);
        tap.finish(&mut screen);
        assert_eq!(texts(&tap), expected, "{start:?}");
    }
}

#[test]
fn a_cut_hides_older_lines_from_reads() {
    let dir = Scratch::new();
    let history = Arc::new(History::open(&dir.0, Options::default()).unwrap());
    let mut old = Screen::new(10, 4, 1 << 20);
    old.write(b"old\r\n");
    let mut first = Tap::new(history.clone(), &mut old, Start::Origin, false).unwrap();
    first.finish(&mut old);
    // A new program on a new screen, the old screen discarded.
    let mut new = Screen::new(10, 4, 1 << 20);
    let mut second = Tap::new(history.clone(), &mut new, Start::Top, true).unwrap();
    second.cut();
    new.write(b"new\r\n");
    second.finish(&mut new);
    let all = history.read(0, usize::MAX).unwrap();
    let marked: Vec<(&str, bool)> =
        all.iter().map(|l| (l.text.as_str(), l.flags & flags::CLEAR_BOUNDARY != 0)).collect();
    assert_eq!(marked, [("old", false), ("new", true)]);
}
