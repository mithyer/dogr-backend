use super::fixture::{Scratch, filled, mixed, push, small, stored, until};
use super::*;
use crate::history::{Options, reflow::reflow};
use std::sync::Arc;
use std::time::Duration;

/// `height` of a stored line, reading its bitmap the way the index will.
fn rows_of(line: &Stored, cols: u16) -> u32 {
    let wide = (line.flags & flags::HAS_WIDE != 0).then(|| line::wide_entries(&line.style).unwrap());
    height(line.display_cols, wide, cols)
}

/// How many rows the scratch terminal lays the line out in.
fn laid_out(line: &Stored, cols: u16) -> u32 {
    reflow(std::slice::from_ref(line), cols).len() as u32
}

/// Texts that stress the rule at every width: plain, empty, wide only, wide mixed with narrow at both parities,
/// emoji, combining marks, text-or-emoji presentation, keycaps, Hangul and styled runs.
const CORPUS: &[&str] = &[
    "",
    "a",
    "abcdefghijklmnopqrstuvwxyz0123456789",
    "你",
    "你好啊世界你好啊世界",
    "a你b好c啊d世e界f",
    "ab你好cd啊世ef界",
    "你a好b啊c世d界e",
    "😀😀😀😀😀😀",
    "x😀y😀z",
    "e\u{301}e\u{301}e\u{301} café 你\u{301}好",
    "\x1b[1;31m你好\x1b[0m plain \x1b[4mword\x1b[0m 世界",
    "ｆｕｌｌｗｉｄｔｈ ｔｅｘｔ ｗｉｔｈ ｎａｒｒｏｗ",
    "日本語のテキストと English mixed 한국어 text 中文",
    "1️⃣2️⃣3️⃣ keycaps #️⃣",
    "❤️ ✔️ ☺️ text-vs-emoji ⌚ ☎",
    "한글 ᄒ\u{1161}\u{11ab} jamo",
];

/// Characters made of several code points that a terminal joins into one cell: a family and a job (zero-width
/// joiners), flags, skin tones and a Devanagari conjunct.
const JOINED: &[&str] = &["👨‍👩‍👧‍👦 family 👨‍👩‍👧‍👦", "🇯🇵🇺🇸 flags 🇩🇪", "👍🏽👍🏿 skin 👋🏻", "🧑‍💻🧑‍🚀 job 🏳️‍🌈", "क्षि हिन्दी निर्णय"];

/// The widths the count is checked at: every one up to a wide window, and two common terminal widths.
fn widths() -> impl Iterator<Item = u16> {
    (2..=45).chain([80, 120])
}

#[test]
fn the_count_matches_what_the_scratch_terminal_lays_out_at_every_width() {
    for (n, text) in CORPUS.iter().chain(JOINED).enumerate() {
        let line = stored(n as u64, text);
        for cols in widths() {
            assert_eq!(rows_of(&line, cols), laid_out(&line, cols), "{text:?} at {cols} columns");
        }
    }
}

#[test]
fn at_one_column_every_entry_is_a_row_of_its_own() {
    for (n, text) in CORPUS.iter().enumerate() {
        let line = stored(n as u64, text);
        assert_eq!(rows_of(&line, 1), laid_out(&line, 1), "{text:?} at 1 column");
    }
}

#[test]
fn at_one_column_a_terminal_splits_joined_characters_which_the_count_cannot_see() {
    // A joined character needs two columns, so a one-column terminal keeps its code points in cells of their own. The
    // index has one entry for it and no text, so `terminal.history.metrics` does not offer width 1. If this fails,
    // libghostty no longer splits them and the limit can go.
    for (n, text) in JOINED.iter().enumerate() {
        let line = stored(n as u64, text);
        assert!(laid_out(&line, 1) > rows_of(&line, 1), "{text:?}");
    }
}

#[test]
fn a_line_that_fits_is_one_row_and_a_blank_line_is_one_row_at_any_width() {
    assert_eq!(height(0, None, 1), 1);
    assert_eq!(height(10, None, 10), 1);
    assert_eq!(height(11, None, 10), 2);
    assert_eq!(height(20, None, 10), 2, "a line that fills the last column does not wrap until text follows");
    assert_eq!(height(21, None, 10), 3);
    assert_eq!(height(5, None, 0), 5, "a width of 0 counts as 1");
}

#[test]
fn a_wide_character_that_does_not_fit_leaves_its_row_a_column_short() {
    // 你好啊世界: five wide entries, ten columns. At 5 columns two fit a row (4 columns), so three rows, not two.
    let bits = [0b0001_1111u8];
    assert_eq!(height(10, Some((5, &bits)), 5), 3);
    assert_eq!(height(10, Some((5, &bits)), 10), 1);
}

/// Options whose passes take a while and give up soon, and whose indexes are cached in `cache`.
fn slow(cache: Arc<IndexCache>, pause_ms: u64, idle_ms: u64) -> Options {
    let (idle, pause) = (Duration::from_millis(idle_ms), Duration::from_millis(pause_ms));
    let metrics = Config { cache, idle, pause, ..Config::default() };
    Options { metrics, ..small() }
}

/// Ask until the width is counted.
fn ready(history: &Arc<History>, cols: u16) -> Layout {
    match history.metrics().ask(history, cols, Duration::from_secs(20)) {
        Answer::Ready(layout) => layout,
        Answer::Building(p) => panic!("still building at {cols} columns, {p}"),
        Answer::Failed => panic!("failed at {cols} columns"),
    }
}

/// Compare a layout with the rows the scratch terminal gives for the same lines.
fn assert_matches_reflow(history: &History, layout: &Layout, lines: &[Stored], cols: u16) {
    let rows = reflow(lines, cols);
    let first = lines[0].seq;
    assert_eq!(layout.total(history).unwrap(), rows.len() as u64, "total at {cols}");
    let last = lines.last().unwrap().seq;
    // Places around block edges, the head, the tail and the ends.
    for seq in [first, first + 1, 1023, 1024, 1025, 2047, 2048, 3000, 3071, 3072, last - 1, last] {
        let Some(want) = rows.iter().position(|r| r.seq == seq && r.sub_wrap == 0) else { continue };
        assert_eq!(layout.row_of(history, seq).unwrap(), want as u64, "row of line {seq} at {cols}");
    }
    for row in (0..rows.len()).step_by(37).chain([rows.len() - 1]) {
        let want = Some((rows[row].seq, rows[row].sub_wrap));
        assert_eq!(layout.locate(history, row as u64).unwrap(), want, "row {row} at {cols}");
    }
    assert_eq!(layout.locate(history, rows.len() as u64).unwrap(), None);
    assert_eq!(layout.row_of(history, last + 1).unwrap(), rows.len() as u64, "the row after the last line");
    // Many lines at once, in no order and with repeats, past either end too: each is where the full reflow has it.
    let mut seqs: Vec<u64> = (first..=last + 1).step_by(61).collect();
    seqs.reverse();
    seqs.extend([last, first, 1024, 1024, 0, last + 99]);
    let together = layout.rows_of(history, &seqs).unwrap();
    for (seq, row) in seqs.iter().zip(&together) {
        let seq = (*seq).clamp(first, last + 1);
        let want = rows.iter().position(|r| r.seq == seq && r.sub_wrap == 0).unwrap_or(rows.len());
        assert_eq!(*row, want as u64, "line {seq} among many at {cols}");
    }
}

#[test]
fn the_layout_totals_and_places_match_a_full_reflow() {
    let scratch = Scratch::new();
    let history = filled(&scratch, small(), 3500, mixed);
    let lines = history.read(0, 3500).unwrap();
    for cols in [2u16, 3, 5, 9, 40, 80] {
        assert_matches_reflow(&history, &ready(&history, cols), &lines, cols);
    }
}

#[test]
fn lines_before_a_cut_are_not_counted_and_row_zero_is_the_first_line_after_it() {
    let scratch = Scratch::new();
    let history = filled(&scratch, small(), 1500, mixed);
    history.cut();
    push(&history, (1500..4000).map(mixed));
    // The cut is in the middle of a block, so the head is counted from the lines.
    let lines = history.read(1500, 2500).unwrap();
    let layout = ready(&history, 7);
    assert_matches_reflow(&history, &layout, &lines, 7);
    assert_eq!(layout.row_of(&history, 1500).unwrap(), 0);
    assert_eq!(layout.locate(&history, 0).unwrap(), Some((1500, 0)));
}

#[test]
fn lines_evicted_from_disk_drop_out_of_a_width_that_was_counted() {
    let scratch = Scratch::new();
    let opts = Options { disk_bytes: 120_000, ..small() };
    let history = filled(&scratch, opts, 3000, mixed);
    let before = ready(&history, 5);
    push(&history, (3000..12000).map(mixed));
    until("the oldest segments to go", || history.visible_from() > 3000);
    let base = history.visible_from();
    let lines = history.read(base, (history.next_seq() - base) as usize).unwrap();
    let after = ready(&history, 5);
    assert!(after.first > before.first, "blocks below the new base are dropped");
    assert_matches_reflow(&history, &after, &lines, 5);
}

#[test]
fn a_width_is_counted_once_and_extended_as_lines_arrive() {
    let scratch = Scratch::new();
    let history = filled(&scratch, small(), 3000, mixed);
    let first = ready(&history, 6);
    assert_eq!(first.cum.len(), 2, "two whole blocks, and the rest is the tail");
    push(&history, (3000..5000).map(mixed));
    let more = ready(&history, 6);
    assert_eq!(more.cum.len(), 4);
    assert_eq!(more.cum[..2], first.cum[..], "a block that is counted is never counted again");
    assert_matches_reflow(&history, &more, &history.read(0, 5000).unwrap(), 6);
}

#[test]
fn a_slow_pass_answers_building_with_its_progress_and_goes_on() {
    let scratch = Scratch::new();
    let history = filled(&scratch, slow(IndexCache::new(INDEX_BYTES), 40, 5000), 6_200, mixed);
    let Answer::Building(progress) = history.metrics().ask(&history, 8, Duration::from_millis(100)) else {
        panic!("a pass that waits 40 ms per block cannot be done in 100 ms")
    };
    assert!(progress > 0.0 && progress < 1.0, "{progress}");
    assert_eq!(history.metrics().running(), 1);
    // Asking again goes on from what is counted instead of starting over, and ends with the same answer.
    assert_matches_reflow(&history, &ready(&history, 8), &history.read(0, 6_200).unwrap(), 8);
    until("the pass to stop once caught up", || history.metrics().running() == 0);
}

#[test]
fn a_dragged_window_leaves_at_most_four_passes_and_none_once_nobody_asks() {
    let scratch = Scratch::new();
    let history = filled(&scratch, slow(IndexCache::new(INDEX_BYTES), 20, 300), 20_000, mixed);
    for cols in 2..=21 {
        history.metrics().ask(&history, cols, Duration::ZERO);
    }
    // A pass that was told to stop does so at its next block: wait for that (a fixed sleep is a guess a loaded
    // machine can lose) and look at the count the wait ended on, so the survivors are counted at that moment.
    let mut left = usize::MAX;
    until("the passes told to stop to stop", || {
        left = history.metrics().running();
        left <= MAX_PASSES
    });
    assert!(left > 0, "the passes nobody was told to stop are still counting");
    until("every pass to give up", || history.metrics().running() == 0);
}

#[test]
fn a_pass_nobody_asks_about_any_more_stops_with_what_it_has_counted() {
    let scratch = Scratch::new();
    // 10 blocks at 40 ms each would take 0.4 s; nobody asks again after the first time.
    let history = filled(&scratch, slow(IndexCache::new(INDEX_BYTES), 40, 100), 10_500, mixed);
    assert!(matches!(history.metrics().ask(&history, 6, Duration::ZERO), Answer::Building(_)));
    until("the pass to give up", || history.metrics().running() == 0);
    let counted = history.metrics().widths.lock().unwrap()[0].lock().cum.len();
    assert!(counted > 0 && counted < 10, "{counted} of 10 blocks counted");
    // What it counted is kept: the next ask goes on from it and agrees with a full reflow.
    assert_matches_reflow(&history, &ready(&history, 6), &history.read(0, 10_500).unwrap(), 6);
}

#[test]
fn peek_gives_a_counted_width_and_never_starts_a_pass() {
    let scratch = Scratch::new();
    let history = filled(&scratch, small(), 3000, mixed);
    assert!(history.metrics().peek(&history, 5).is_none(), "nothing is counted yet");
    assert_eq!(history.metrics().running(), 0, "peeking started a pass");
    let layout = ready(&history, 5);
    let peeked = history.metrics().peek(&history, 5).expect("the width is counted now");
    assert_eq!(peeked.total(&history).unwrap(), layout.total(&history).unwrap());
    assert!(history.metrics().peek(&history, 6).is_none(), "another width is not");
    assert_eq!(history.metrics().running(), 0);
}

#[test]
fn counts_are_in_use_until_nobody_has_asked_for_the_keep_time() {
    let scratch = Scratch::new();
    let keep = Duration::from_millis(150);
    let metrics = Config { cache: IndexCache::new(INDEX_BYTES), keep, ..Config::default() };
    let history = filled(&scratch, Options { metrics, ..small() }, 100, mixed);
    assert!(!history.metrics().in_use(), "nobody has asked yet");
    ready(&history, 5);
    assert!(history.metrics().in_use());
    until("the keep time to pass", || !history.metrics().in_use());
    // Asking again is a use again: the viewer is back.
    ready(&history, 5);
    assert!(history.metrics().in_use());
}

#[test]
fn closing_a_history_drops_its_indexes_even_when_no_pass_is_running() {
    let scratch = Scratch::new();
    let cache = IndexCache::new(INDEX_BYTES);
    let history = filled(&scratch, slow(cache.clone(), 0, 5000), 3000, mixed);
    ready(&history, 5);
    until("the pass to end", || history.metrics().running() == 0);
    assert!(cache.used() > 0);
    history.discard();
    assert_eq!(cache.used(), 0);
}

#[test]
fn closing_a_history_stops_its_passes_and_drops_its_indexes() {
    let scratch = Scratch::new();
    let cache = IndexCache::new(INDEX_BYTES);
    let history = filled(&scratch, slow(cache.clone(), 20, 5000), 12_500, mixed);
    history.metrics().ask(&history, 5, Duration::from_millis(60));
    assert!(cache.used() > 0);
    history.discard();
    until("the pass to stop", || history.metrics().running() == 0);
    until("the indexes to go", || cache.used() == 0);
}

#[test]
fn indexes_are_evicted_past_the_budget_and_built_again_when_a_pass_comes_back() {
    // What the indexes of the whole history take when nothing is evicted.
    let roomy = IndexCache::new(INDEX_BYTES);
    let scratch = Scratch::new();
    let history = filled(&scratch, slow(roomy.clone(), 0, 5000), 6000, mixed);
    ready(&history, 5);
    let (full, segments) = (roomy.used(), history.disk_view().starts.len());
    assert!(segments > 4, "{segments} segments");
    drop(history);

    let cache = IndexCache::new(full / 10);
    let scratch = Scratch::new();
    let history = filled(&scratch, slow(cache.clone(), 0, 5000), 6000, mixed);
    let lines = history.read(0, 6000).unwrap();
    // The answer is the same, and the cache kept to its budget plus the segment in use.
    assert_matches_reflow(&history, &ready(&history, 5), &lines, 5);
    assert!(cache.used() < full / 2, "{} of {full} bytes cached", cache.used());
    // The first segments were evicted, so another width builds them again.
    assert_matches_reflow(&history, &ready(&history, 9), &lines, 9);
    assert!(cache.used() < full / 2, "{} of {full} bytes cached", cache.used());
}

#[test]
fn blocks_below_the_base_are_dropped_and_the_totals_move_with_it() {
    let mut w = Width {
        cols: 5,
        first: 2,
        cum: Arc::new(vec![10, 25, 30, 41]),
        running: false,
        cancel: false,
        failed: false,
        closed: false,
        asked: Instant::now(),
    };
    w.rebase(2 * BLOCK);
    assert_eq!((w.first, w.cum.len()), (2, 4), "a base on a block edge drops nothing");
    w.rebase(3 * BLOCK + 1);
    assert_eq!((w.first, &w.cum[..]), (4, &[5, 16][..]), "two blocks go, and the totals start again from the third");
    w.rebase(100 * BLOCK);
    assert_eq!((w.first, w.cum.len()), (100, 0), "a base past everything counted drops all of it");
    assert!(!w.behind(100 * BLOCK) && w.behind(101 * BLOCK));
    w.push(7);
    w.skip(100);
    assert_eq!((w.first, w.cum.len()), (101, 0), "a block that was lost is left out");
    assert_eq!(w.progress(103 * BLOCK), 0.0);
}

#[test]
fn a_stored_line_counts_like_its_blob_says() {
    // `stored_height` is what counts the lines still in the write buffer, so it has to agree with the index.
    let line = stored(0, "你好啊世界");
    assert_eq!(stored_height(&line, 5), 3);
    let broken = Stored { style: vec![9, 9], ..line };
    assert_eq!(stored_height(&broken, 5), 2, "an unreadable blob counts the line as narrow");
}

/// Audit #20a: `make_room` marks older passes cancelled without waiting for them to stop before spawning a new
/// thread, so rapid multi-width asks during a window drag exceed `MAX_PASSES` concurrently.
#[test]
fn rapid_width_asks_never_exceed_max_passes() {
    let scratch = Scratch::new();
    let history = filled(&scratch, slow(IndexCache::new(INDEX_BYTES), 40, 5000), 4096, mixed);
    let mut peak = 0;
    for cols in 40..52u16 {
        let _ = history.metrics().ask(&history, cols, Duration::ZERO);
        peak = peak.max(history.metrics().running());
    }
    until("passes to finish", || history.metrics().running() == 0);
    assert!(peak <= MAX_PASSES, "peak concurrent passes was {peak}, exceeding MAX_PASSES ({MAX_PASSES})");
}

/// Audit #20b: `cell()` refuses to evict running widths and only evicts at most one idle entry (`if`, not
/// `while`), so once a burst pushes `widths.len()` past `MAX_WIDTHS` it stays above the cap permanently.
#[test]
fn cached_widths_return_to_max_widths_after_burst() {
    let scratch = Scratch::new();
    let history = filled(&scratch, slow(IndexCache::new(INDEX_BYTES), 30, 5000), 2048, mixed);
    for cols in 40..52u16 {
        let _ = history.metrics().ask(&history, cols, Duration::ZERO);
    }
    until("burst passes to stop", || history.metrics().running() == 0);
    for cols in 40..52u16 {
        assert!(matches!(history.metrics().ask(&history, cols, Duration::from_secs(5)), Answer::Ready(_)));
    }
    // Asking for one more width after everything is idle still leaves 12 cached widths (> MAX_WIDTHS = 8).
    assert!(matches!(history.metrics().ask(&history, 52, Duration::from_secs(5)), Answer::Ready(_)));
    let cached = (40..=52u16).filter(|&c| history.metrics().peek(&history, c).is_some()).count();
    assert!(cached <= MAX_WIDTHS, "{cached} widths remained cached, exceeding MAX_WIDTHS ({MAX_WIDTHS})");
}
