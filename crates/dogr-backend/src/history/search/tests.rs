use super::*;
use std::cell::Cell;

/// Lines `base..base + n`: line `k` is `L<k>`, then `err` `k % 4` times in varying case, then padding, so the matches
/// per line and the line lengths differ.
struct Corpus {
    base: u64,
    lines: Vec<Stored>,
    /// How many times `read` was called.
    reads: Cell<u32>,
}

impl Corpus {
    fn new(base: u64, n: u64) -> Corpus {
        let lines = (base..base + n)
            .map(|k| {
                let word = ["err", "ERR", "Err", "eRr"][(k % 4) as usize];
                let text = format!(
                    "L{k} {}{}",
                    format!("{word} ").repeat((k % 4) as usize),
                    "x".repeat((k % 3 * 10) as usize)
                );
                Stored { seq: k, flags: 0, display_cols: text.len() as u32, text, style: Vec::new() }
            })
            .collect();
        Corpus { base, lines, reads: Cell::new(0) }
    }
    fn of(texts: &[&str]) -> Corpus {
        let lines = texts
            .iter()
            .enumerate()
            .map(|(k, t)| Stored { seq: k as u64, flags: 0, display_cols: 0, text: (*t).into(), style: Vec::new() })
            .collect();
        Corpus { base: 0, lines, reads: Cell::new(0) }
    }
    fn bounds(&self) -> Bounds {
        Bounds { base: self.base, end: self.base + self.lines.len() as u64 }
    }
    /// Every match, newest first, as `(seq, start, end)`: the oracle the pages are compared with. It is made with
    /// the standard library's search over lowercased ASCII, not with the code under test.
    fn all(&self, needle: &str) -> Vec<(u64, u32, u32)> {
        let needle = needle.to_ascii_lowercase();
        let mut out = Vec::new();
        for l in self.lines.iter().rev() {
            let mut line: Vec<_> = l
                .text
                .to_ascii_lowercase()
                .match_indices(&needle)
                .map(|(i, m)| (l.seq, i as u32, (i + m.len()) as u32))
                .collect();
            line.reverse();
            out.extend(line);
        }
        out
    }
}

impl Lines for Corpus {
    fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>> {
        self.reads.set(self.reads.get() + 1);
        assert!(from >= self.base && to <= self.base + self.lines.len() as u64, "read {from}..{to} outside the lines");
        Ok(self.lines[(from - self.base) as usize..(to - self.base) as usize].to_vec())
    }
}

fn ask(needle: &str) -> Request<'_> {
    Request { needle, regex: false, limit: 200, cols: None, before: None, scan_lines: None, budget: SCAN_BUDGET }
}

fn run(c: &Corpus, req: &Request) -> Outcome {
    search(c, c.bounds(), req, &|| false).unwrap()
}

fn spots(hits: &[Hit]) -> Vec<(u64, u32, u32)> {
    hits.iter().map(|h| (h.seq, h.byte_start, h.byte_end)).collect()
}

#[test]
fn matches_come_newest_first_with_their_place_in_the_line() {
    let c = Corpus::of(&["no", "err one, err two", "none", "ERR"]);
    let out = run(&c, &ask("err"));
    assert_eq!(spots(&out.hits), [(3, 0, 3), (1, 9, 12), (1, 0, 3)]);
    assert_eq!((out.done, out.next_before, out.scanned_lines), (true, None, 4));
    assert_eq!(out.found, 3);
}

#[test]
fn occurrences_do_not_overlap() {
    let c = Corpus::of(&["aaaaa"]);
    assert_eq!(spots(&run(&c, &ask("aa")).hits), [(0, 2, 4), (0, 0, 2)]);
}

#[test]
fn ascii_letters_match_in_either_case_and_everything_else_byte_for_byte() {
    let c = Corpus::of(&["Error ERROR error", "caf\u{e9} CAF\u{c9}", "\u{4e2d}\u{6587}"]);
    assert_eq!(run(&c, &ask("eRRor")).hits.len(), 3);
    // A letter outside ASCII keeps its case: é is not É.
    assert_eq!(spots(&run(&c, &ask("caf\u{e9}")).hits), [(1, 0, 5)]);
    assert_eq!(spots(&run(&c, &ask("\u{4e2d}\u{6587}")).hits), [(2, 0, 6)]);
}

#[test]
fn the_preview_is_the_text_around_the_match_with_the_match_marked() {
    let long = format!("{}needle{}", "a".repeat(100), "b".repeat(200));
    let c = Corpus::of(&["short needle line", &long, &format!("{}needle", "\u{4e2d}".repeat(60))]);
    let by_seq = |seq| run(&c, &ask("NEEDLE")).hits.into_iter().find(|h| h.seq == seq).unwrap();
    for seq in 0..3 {
        let h = by_seq(seq);
        assert_eq!(&h.preview[h.preview_start as usize..h.preview_end as usize], "needle", "{h:?}");
        assert_eq!(h.preview_end - h.preview_start, h.byte_end - h.byte_start);
    }
    assert_eq!(by_seq(0).preview, "short needle line");
    let h = by_seq(1);
    assert_eq!(h.preview, format!("\u{2026}{}needle{}\u{2026}", "a".repeat(40), "b".repeat(80)));
    // Characters are never cut in half: 40 of them before the match, whatever their size.
    let h = by_seq(2);
    assert_eq!(h.preview, format!("\u{2026}{}needle", "\u{4e2d}".repeat(40)));
}

#[test]
fn with_a_width_each_match_says_which_wrapped_row_it_starts_in() {
    let c = Corpus::of(&["abcd needle", "x", "needle abcdefgh needle"]);
    let rows = |cols| {
        let out = run(&c, &Request { cols, ..ask("needle") });
        out.hits.iter().map(|h| (h.seq, h.byte_start, h.sub_wrap)).collect::<Vec<_>>()
    };
    // Eight to a row, line 2 is `needle a`, `bcdefgh ` and `needle`: its second match (byte 16) starts the third row.
    assert_eq!(rows(Some(8)), [(2, 16, Some(2)), (2, 0, Some(0)), (0, 5, Some(0))]);
    // Four to a row, byte 16 starts the fifth row and byte 5 of line 0 (`abcd`, ` nee`, `dle`) the second.
    assert_eq!(rows(Some(4)), [(2, 16, Some(4)), (2, 0, Some(0)), (0, 5, Some(1))]);
    // Without a width, no row is told, and the search never fills in the scrollbar row itself.
    let out = run(&c, &ask("needle"));
    assert!(out.hits.iter().all(|h| h.sub_wrap.is_none() && h.visual_row.is_none()));
}

#[test]
fn a_page_of_exactly_limit_matches_that_ends_the_history_is_done() {
    let c = Corpus::of(&["err", "x", "err"]);
    let out = run(&c, &Request { limit: 2, ..ask("err") });
    assert_eq!((out.hits.len(), out.done, out.next_before), (2, true, None));
    // One match more and the page is full with more behind it: the cursor is the oldest match of the page.
    let out = run(&c, &Request { limit: 1, ..ask("err") });
    assert_eq!(
        (spots(&out.hits), out.done, out.next_before),
        (vec![(2, 0, 3)], false, Some(Cursor { seq: 2, byte_offset: 0 }))
    );
}

#[test]
fn pages_chained_by_next_before_are_the_whole_list_at_any_limit_range_and_budget() {
    let c = Corpus::new(100, 700);
    let all = c.all("err");
    assert!(all.len() > 800);
    for limit in [1, 2, 3, 7, 50, 1000] {
        for scan_lines in [None, Some(1), Some(2), Some(5), Some(300)] {
            for budget in [1, 60, SCAN_BUDGET] {
                let ctx = format!("limit {limit}, range {scan_lines:?}, budget {budget}");
                let (mut got, mut moved, mut req) =
                    (Vec::new(), 0, Request { limit, scan_lines, budget, ..ask("err") });
                loop {
                    let out = run(&c, &req);
                    assert!(out.hits.len() <= limit, "{ctx}");
                    got.extend(spots(&out.hits));
                    moved += out.scanned_lines;
                    let Some(next) = out.next_before else {
                        assert!(out.done, "{ctx}");
                        break;
                    };
                    assert!(!out.done, "{ctx}");
                    // Every call moves on: the cursor is strictly older than the one it was given.
                    assert!(req.before.is_none_or(|b| (next.seq, next.byte_offset) < (b.seq, b.byte_offset)), "{ctx}");
                    if let Some(n) = scan_lines {
                        assert!(out.scanned_lines <= n, "{ctx}");
                    }
                    req.before = Some(next);
                }
                assert_eq!(got, all, "{ctx}");
                assert_eq!(moved, 700, "every line is counted once, however the calls split it: {ctx}");
            }
        }
    }
}

#[test]
fn a_range_scans_exactly_that_many_lines_and_the_next_one_starts_where_it_stopped() {
    let c = Corpus::of(&["a"; 20]);
    let first = run(&c, &Request { scan_lines: Some(5), ..ask("zzz") });
    assert_eq!(
        (first.scanned_lines, first.next_before, first.done),
        (5, Some(Cursor { seq: 15, byte_offset: 0 }), false)
    );
    let second = run(&c, &Request { scan_lines: Some(5), before: first.next_before, ..ask("zzz") });
    assert_eq!((second.scanned_lines, second.next_before), (5, Some(Cursor { seq: 10, byte_offset: 0 })));
    // A range that reaches the oldest line is done, not a window with more behind it.
    let last = run(&c, &Request { scan_lines: Some(10), before: second.next_before, ..ask("zzz") });
    assert_eq!((last.scanned_lines, last.next_before, last.done), (10, None, true));
}

#[test]
fn a_count_counts_what_its_scan_sees_and_returns_no_hits() {
    let c = Corpus::new(0, 400);
    let all = c.all("err");
    let out = run(&c, &Request { limit: 0, ..ask("err") });
    assert_eq!((out.hits.len(), out.found, out.done), (0, all.len() as u64, true));
    // A range counts only its own lines: the newest 50.
    let out = run(&c, &Request { limit: 0, scan_lines: Some(50), ..ask("err") });
    assert_eq!(out.found, all.iter().filter(|m| m.0 >= 350).count() as u64);
    assert_eq!(out.next_before, Some(Cursor { seq: 350, byte_offset: 0 }));
}

#[test]
fn a_cursor_inside_a_line_wants_only_the_matches_before_it() {
    let c = Corpus::of(&["err err err", "err"]);
    let out = run(&c, &Request { before: Some(Cursor { seq: 0, byte_offset: 8 }), ..ask("err") });
    assert_eq!(spots(&out.hits), [(0, 4, 7), (0, 0, 3)]);
    // The line the cursor is in is not counted: the earlier call that made the cursor counted it.
    assert_eq!(out.scanned_lines, 0);
    let out = run(&c, &Request { before: Some(Cursor { seq: 0, byte_offset: 0 }), ..ask("err") });
    assert_eq!((out.hits.len(), out.done, out.scanned_lines), (0, true, 0));
}

#[test]
fn a_cursor_past_the_newest_line_starts_at_the_newest_and_one_below_the_oldest_is_done() {
    let c = Corpus::new(10, 5);
    let everything = run(&c, &ask("err"));
    let past = run(&c, &Request { before: Some(Cursor { seq: 900, byte_offset: 5 }), ..ask("err") });
    assert_eq!(everything, past);
    let gone = run(&c, &Request { before: Some(Cursor { seq: 3, byte_offset: 5 }), ..ask("err") });
    assert_eq!((gone.hits.len(), gone.done, gone.scanned_lines), (0, true, 0));
    // Nothing at all: no lines.
    let none = search(&c, Bounds { base: 15, end: 15 }, &ask("err"), &|| false).unwrap();
    assert_eq!((none.hits.len(), none.done), (0, true));
}

#[test]
fn a_scan_stops_at_the_end_of_the_line_that_passes_the_budget_and_always_moves_on() {
    let c = Corpus::of(&["err", "x".repeat(1000).as_str(), "err", "err"]);
    // The long line passes the budget: it is read whole, and the cursor stops below it.
    let out = run(&c, &Request { budget: 500, ..ask("err") });
    assert_eq!(
        (spots(&out.hits), out.next_before, out.scanned_lines),
        (vec![(3, 0, 3), (2, 0, 3)], Some(Cursor { seq: 1, byte_offset: 0 }), 3)
    );
    // A line that brings the text to exactly the budget is the last one read.
    let exact = run(&c, &Request { budget: 3, ..ask("err") });
    assert_eq!((spots(&exact.hits), exact.next_before), (vec![(3, 0, 3)], Some(Cursor { seq: 3, byte_offset: 0 })));
    // Starting below a line the budget stops at still moves: the cursor is never the one it was given.
    let out = run(&c, &Request { budget: 1, before: out.next_before, ..ask("err") });
    assert_eq!((spots(&out.hits), out.done), (vec![(0, 0, 3)], true));
}

#[test]
fn a_cancel_stops_the_scan_before_the_next_chunk_is_read() {
    let c = Corpus::new(0, 1000);
    // The first chunk is read; the call is cancelled before the second.
    let cancelled = || c.reads.get() >= 1;
    let err = search(&c, c.bounds(), &Request { limit: 0, ..ask("zzz") }, &cancelled).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(c.reads.get(), 1, "it must not read on after it was cancelled");
    // Cancelled from the start: nothing is read.
    let c = Corpus::new(0, 1000);
    assert!(search(&c, c.bounds(), &ask("err"), &|| true).is_err());
    assert_eq!(c.reads.get(), 0);
}

#[test]
fn a_history_that_changed_under_the_read_is_an_error() {
    struct Short(Corpus);
    impl Lines for Short {
        fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>> {
            self.0.read(from, to - 1)
        }
    }
    let c = Short(Corpus::new(0, 10));
    assert!(search(&c, c.0.bounds(), &ask("err"), &|| false).is_err());
}

/// Audit #15: when the oldest segment is evicted between chunk reads during a multi-chunk reverse scan, search
/// should keep the matches already found in newer chunks and finish at the oldest surviving line instead of
/// failing the entire call with an I/O error.
#[test]
fn eviction_mid_scan_returns_found_hits_instead_of_failing() {
    struct Evicting {
        calls: Cell<usize>,
    }
    impl Lines for Evicting {
        fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>> {
            let n = self.calls.get();
            self.calls.set(n + 1);
            // First (newest) chunk succeeds with matches; oldest segment is evicted before the second chunk, which
            // the lines say with `NotFound` (a failing disk is another error, and stays one).
            if n >= 1 {
                return Err(io::Error::new(io::ErrorKind::NotFound, "the oldest lines were evicted"));
            }
            Ok((from..to)
                .map(|seq| Stored { seq, flags: 0, display_cols: 6, text: "needle".into(), style: Vec::new() })
                .collect())
        }
    }
    let lines = Evicting { calls: Cell::new(0) };
    let res = search(&lines, Bounds { base: 0, end: 400 }, &Request { limit: 500, ..ask("needle") }, &|| false);
    let outcome = res.expect("eviction of an older segment mid-scan should not discard matches already found");
    assert!(!outcome.hits.is_empty());
    assert!(outcome.done);
}

/// Every match of `pattern` in the corpus, newest first, as `(seq, start, end)`: found with the `regex` crate on its
/// own, line by line, not by the search under test.
fn regex_spots(c: &Corpus, pattern: &str) -> Vec<(u64, u32, u32)> {
    let re = regex::RegexBuilder::new(pattern).case_insensitive(true).build().unwrap();
    let mut out = Vec::new();
    for l in c.lines.iter().rev() {
        let mut line: Vec<_> = re
            .find_iter(&l.text)
            .filter(|m| !m.is_empty())
            .map(|m| (l.seq, m.start() as u32, m.end() as u32))
            .collect();
        line.reverse();
        out.extend(line);
    }
    out
}

fn ask_regex(pattern: &str) -> Request<'_> {
    Request { regex: true, ..ask(pattern) }
}

#[test]
fn a_regular_expression_finds_its_matches_newest_first_in_either_case() {
    let c = Corpus::of(&["no", "err 12 and ERR 345", "none", "Err 6"]);
    let out = run(&c, &ask_regex(r"err \d+"));
    assert_eq!(spots(&out.hits), [(3, 0, 5), (1, 11, 18), (1, 0, 6)]);
    assert_eq!((out.found, out.done), (3, true));
    // The preview marks the match like a literal's.
    assert_eq!(&out.hits[1].preview[out.hits[1].preview_start as usize..out.hits[1].preview_end as usize], "ERR 345");
}

#[test]
fn a_regular_expression_is_anchored_to_one_line_and_skips_empty_matches() {
    let c = Corpus::of(&["abc", "xabc", "abcx"]);
    assert_eq!(spots(&run(&c, &ask_regex("^abc$")).hits), [(0, 0, 3)]);
    // `z*` matches the empty string everywhere: those are not matches.
    let out = run(&c, &ask_regex("z*"));
    assert_eq!((out.hits.len(), out.found), (0, 0));
    // A match never spans two lines, whatever the pattern says.
    assert!(run(&c, &ask_regex(r"abc\s*xabc")).hits.is_empty());
}

#[test]
fn a_regular_expression_may_match_non_ascii_text_and_cuts_no_character() {
    let c = Corpus::of(&["日本語のテキスト and ÄÖÜ"]);
    let out = run(&c, &ask_regex("ä.ü"));
    assert_eq!(spots(&out.hits), regex_spots(&c, "ä.ü"));
    assert_eq!(out.hits.len(), 1);
    assert_eq!(out.hits[0].preview, "日本語のテキスト and ÄÖÜ");
}

#[test]
fn a_regular_expression_that_does_not_compile_or_is_too_big_is_invalid_input() {
    let c = Corpus::of(&["abc"]);
    for pattern in ["a(b", "[z-a]", r"(a{1000}){1000}"] {
        let e = search(&c, c.bounds(), &ask_regex(pattern), &|| false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{pattern}: {e}");
    }
    // The same text is fine as a literal.
    assert!(search(&c, c.bounds(), &ask("a(b"), &|| false).is_ok());
}

#[test]
fn a_match_longer_than_the_preview_keeps_its_place_and_shows_its_first_part() {
    let long = format!("start {} end", "w".repeat(3000));
    let c = Corpus::of(&[&long]);
    let out = run(&c, &ask_regex("w+"));
    let h = &out.hits[0];
    assert_eq!((h.byte_start, h.byte_end), (6, 3006));
    assert_eq!((h.preview_start, h.preview_end), (6, 6 + PREVIEW_MATCH as u32));
    assert!(h.preview.len() < 1300, "{}", h.preview.len());
}

#[test]
fn pages_of_a_regular_expression_chained_by_next_before_are_the_whole_list() {
    let c = Corpus::new(0, 40);
    let want = regex_spots(&c, r"er+\b");
    assert!(want.len() > 20);
    for limit in [1, 2, 5, 7] {
        let mut got = Vec::new();
        let mut before = None;
        loop {
            let out = run(&c, &Request { limit, before, scan_lines: Some(3), ..ask_regex(r"er+\b") });
            got.extend(spots(&out.hits));
            if out.done {
                break;
            }
            before = out.next_before;
        }
        assert_eq!(got, want, "limit {limit}");
    }
}
