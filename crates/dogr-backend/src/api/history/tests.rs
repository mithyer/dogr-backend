//! The metrics call's states, and which finished terminals keep their history open for it.

use super::*;
use crate::history::Options;
use crate::history::metrics::{Config, INDEX_BYTES, IndexCache, fixture};
use crate::history::search::Hit;
use crate::paths::Paths;
use crate::runtime::now_ms;
use std::time::Duration;

/// The lines of a history that holds `lines` mixed lines and counts slowly: `pause` after each block of 1,024.
fn slow_source(scratch: &fixture::Scratch, lines: usize, pause: Duration) -> Source {
    let metrics = Config { cache: IndexCache::new(INDEX_BYTES), pause, ..Config::default() };
    let history = fixture::filled(scratch, Options { metrics, ..fixture::small() }, lines, fixture::mixed);
    Source { live_start: history.next_seq(), history, live: Vec::new(), alt_screen: false }
}

#[test]
fn a_count_that_is_not_done_in_time_says_building_with_its_progress() {
    let scratch = fixture::Scratch::new();
    // Four blocks of 1,024 lines at 100 ms each: not done in 20 ms, done well within 20 s.
    let source = slow_source(&scratch, 4096, Duration::from_millis(100));
    let end = source.live_start;

    let early = count(&source, end, 80, Duration::from_millis(20)).unwrap();
    assert_eq!(early.state(), HistoryState::Building);
    assert_eq!(early.total, None);
    assert!(early.progress.is_some_and(|p| (0.0..1.0).contains(&p)), "{:?}", early.progress);

    let done = count(&source, end, 80, Duration::from_secs(20)).unwrap();
    assert_eq!(done.state(), HistoryState::Ok);
    assert_eq!(done.progress, None, "a counted width has no progress to report");
    let lines = source.history.read(0, 4096).unwrap();
    let rows: u64 = lines.iter().map(|l| u64::from(stored_height(l, 80))).sum();
    assert_eq!(done.total, Some(rows));
}

#[test]
fn a_counted_history_with_a_gap_says_gap_and_a_running_count_says_building_whatever_the_disk() {
    let state = |total, healthy| Counted { total, progress: None, healthy }.state();
    assert_eq!(state(Some(10), true), HistoryState::Ok);
    assert_eq!(state(Some(10), false), HistoryState::Gap);
    assert_eq!(state(None, true), HistoryState::Building);
    assert_eq!(state(None, false), HistoryState::Building);
}

/// A core in a scratch folder, and the folder.
fn test_core() -> (Arc<Core>, std::path::PathBuf) {
    let root = crate::test_tmp().join(format!("dgrn-api-history-{}", crate::platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    (core, root)
}

// TEST target for api/history.rs[try_snapshot]
#[tokio::test]
async fn a_finished_terminals_history_stays_open_after_a_count_and_while_its_counts_are_asked() {
    let (core, root) = test_core();
    // Three finished terminals with a history each: read as a page, read for a count, read after a count was asked.
    let ids = {
        let mut st = core.lock();
        let mut finished = || {
            let argv = vec!["sh".into()];
            let id = st.reg.create(crate::terminals::NewTerminal { argv, ..Default::default() }, now_ms()).unwrap();
            st.reg.finish(id, Some(0), None, "exited", now_ms());
            id
        };
        let ids = [finished(), finished(), finished()];
        for id in ids {
            assert!(core.history(&mut st, id, true).is_some());
        }
        ids
    };
    let [page, count_call, asked] = ids;
    let history = core.lock().histories[&asked].clone();
    history.metrics().ask(&history, 5, Duration::from_secs(5));

    assert!(try_snapshot(&core, page, false).is_some());
    assert!(try_snapshot(&core, count_call, true).is_some());
    assert!(try_snapshot(&core, asked, false).is_some());
    let kept = ids.map(|id| core.lock().histories.contains_key(&id));
    drop(history);
    drop(core);
    std::fs::remove_dir_all(&root).ok();
    assert_eq!(kept, [false, true, true], "(page of a finished terminal, count call, page after a count was asked)");
}

/// Audit #11: `copy()` sums only `l.text.len()` without counting the `'\n'` line separator, so selecting 9M
/// empty lines bypasses `COPY_MAX_BYTES` (8 MiB) and allocates ~8.58 MiB of newlines.
#[test]
fn copy_of_empty_lines_respects_copy_max_bytes() {
    struct EmptyLines;
    impl Lines for EmptyLines {
        fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>> {
            Ok((from..to)
                .map(|seq| Stored {
                    seq,
                    flags: crate::history::flags::EMPTY,
                    display_cols: 0,
                    text: String::new(),
                    style: Vec::new(),
                })
                .collect())
        }
    }
    let n = 9_000_000u64;
    let res = copy(
        &EmptyLines,
        Bounds { base: 0, end: n },
        80,
        Edge { seq: 0, sub_wrap: 0, col: 0 },
        Edge { seq: n - 1, sub_wrap: 0, col: 0 },
    );
    assert!(
        res.is_err(),
        "copying 9M empty lines bypassed COPY_MAX_BYTES and returned {} bytes",
        res.as_ref().map_or(0, String::len)
    );
}

/// Audit #12: if `history.cut()` runs between `snapshot()` and `fetch_page()`, `metrics.peek()` returns a
/// `Layout` whose `base` is ahead of `bounds.base`, producing contradictory `first_visual_row` / `total_visual_rows`.
#[test]
fn fetch_page_after_concurrent_cut_keeps_consistent_visual_rows() {
    let scratch = fixture::Scratch::new();
    let history = fixture::filled(&scratch, fixture::small(), 50, fixture::mixed);
    let source =
        Source { live_start: history.next_seq(), history: history.clone(), live: Vec::new(), alt_screen: false };
    let bounds = Bounds { base: 0, end: 50 };
    assert!(matches!(history.metrics().ask(&history, 80, Duration::from_secs(5)), Answer::Ready(_)));

    history.cut();
    let (page, numbers) =
        fetch_page(&source, bounds, 80, 20, Place::At(At::After(Anchor { seq: 0, sub_wrap: 0 })), None).unwrap();
    assert_eq!(page.rows.len(), 20);
    if let Some((first_row, total_rows)) = numbers {
        assert!(
            total_rows >= page.rows.len() as u64 && first_row > 0,
            "inconsistent scrollbar numbers for 20 rows from seq 1: first_visual_row={first_row}, total_visual_rows={total_rows}"
        );
    }
}

/// The ids of a page's rows, to compare which rows a budget kept.
fn ids(rows: &[crate::history::reflow::VisualRow]) -> Vec<(u64, u32)> {
    rows.iter().map(|r| (r.seq, r.sub_wrap)).collect()
}

// TEST target for api/history.rs[fetch_page, center]
#[test]
fn a_page_over_its_budget_is_cut_away_from_the_row_asked_for_and_says_so() {
    let scratch = fixture::Scratch::new();
    let history = fixture::filled(&scratch, fixture::small(), 200, fixture::mixed);
    let source = Source { live_start: history.next_seq(), history, live: Vec::new(), alt_screen: false };
    let bounds = Bounds { base: 0, end: 200 };
    let anchor = Anchor { seq: 100, sub_wrap: 0 };
    // Counted at this width, so the pages come with the numbers of the scrollbar.
    let counted = source.history.metrics().ask(&source.history, 80, Duration::from_secs(5));
    assert!(matches!(counted, Answer::Ready(_)));
    let places = [
        Place::At(At::Before(anchor)),
        Place::At(At::After(anchor)),
        Place::At(At::Around(anchor)),
        Place::At(At::Tail { scroll_up: 0, scroll_cols: 80 }),
    ];
    for place in places {
        let name = match &place {
            Place::At(At::Before(_)) => "before",
            Place::At(At::After(_)) => "after",
            Place::At(At::Around(_)) => "around",
            _ => "tail",
        };
        let again = || match &place {
            Place::At(at) => Place::At(*at),
            Place::Row(row) => Place::Row(*row),
        };
        let (whole, whole_numbers) = fetch_page(&source, bounds, 80, 40, again(), None).unwrap();
        assert_eq!(whole.rows.len(), 40, "{name}");
        // A budget of the cost of the middle ten rows: the page is cut, and never to nothing.
        let costs = history_wire::costs(&whole.rows, false);
        let max = costs[15..25].iter().sum::<usize>();
        let budget = Some(Budget { max, plain: false });
        let (cut, numbers) = fetch_page(&source, bounds, 80, 40, again(), budget).unwrap();
        assert!(!cut.rows.is_empty() && cut.rows.len() < whole.rows.len(), "{name}: {}", cut.rows.len());
        let kept = history_wire::costs(&cut.rows, false).iter().sum::<usize>();
        assert!(kept <= max, "{name}: the rows kept cost {kept} of {max}");
        // The rows kept are one run of the whole page: the same rows, none skipped.
        let (all, some) = (ids(&whole.rows), ids(&cut.rows));
        let start = all.iter().position(|id| *id == some[0]).unwrap();
        assert_eq!(all[start..start + some.len()], some[..], "{name}");
        match name {
            "before" | "tail" => assert_eq!(start + some.len(), all.len(), "{name} keeps the newest rows"),
            "after" => assert_eq!(start, 0, "after keeps the oldest rows"),
            // Around: the row asked for is among those that stay.
            _ => assert!(some.contains(&(100, 0)), "around keeps the anchor's row: {some:?}"),
        }
        // What was cut is more of the terminal on that side; the other side says what the whole page said.
        assert_eq!(cut.more_before, whole.more_before || start > 0, "{name}");
        assert_eq!(cut.more_after, whole.more_after || start + some.len() < all.len(), "{name}");
        assert!(cut.more_before || cut.more_after, "{name}");
        // The scrollbar numbers describe the page that is sent: its first row, not the first of the whole page.
        let (first_row, whole_first) = (numbers.expect(name).0, whole_numbers.expect(name).0);
        assert_eq!(first_row > whole_first, start > 0, "{name}: {first_row} and {whole_first}");
    }

    // One row stays however little the budget is.
    let (one, _) =
        fetch_page(&source, bounds, 80, 40, Place::At(At::After(anchor)), Some(Budget { max: 1, plain: false }))
            .unwrap();
    assert_eq!(one.rows.len(), 1);
    assert!(one.more_after);
}

/// Audit #13: if the oldest segment is evicted right after `metrics.peek()`, computing the optional `visual_row`
/// (`rows_before_each`) returns `NotFound`. `number_rows` must then leave the row out instead of failing the whole
/// `terminal.history.search` call, even when the only hit is on the live screen.
#[test]
fn evicted_old_segment_does_not_fail_visual_row_for_live_search_hit() {
    let scratch = fixture::Scratch::new();
    let opts = Options { segment_bytes: 512, disk_bytes: 64 << 20, ..fixture::small() };
    let history = fixture::filled(&scratch, opts, 200, fixture::mixed);
    let view = history.disk_view();
    assert!(view.starts.len() >= 2, "expected >= 2 segments, got {:?}", view.starts);
    assert!(matches!(history.metrics().ask(&history, 80, Duration::from_secs(5)), Answer::Ready(_)));

    let live_line =
        Stored { seq: history.next_seq(), flags: 0, display_cols: 6, text: "needle".into(), style: Vec::new() };
    let source =
        Source { live_start: history.next_seq(), history: history.clone(), live: vec![live_line], alt_screen: false };
    let layout = history.metrics().peek(&history, 80).unwrap();
    crate::history::store::evict_dir_before(&view.dir, view.starts[1]).unwrap();

    // The layout is still the one the search snapshot saw (`base` 0), but the lines under it are gone.
    assert_eq!(layout.base(), 0);
    let mut hits = vec![Hit {
        seq: source.live_start,
        byte_start: 0,
        byte_end: 6,
        preview: "needle".into(),
        preview_start: 0,
        preview_end: 6,
        sub_wrap: Some(0),
        visual_row: None,
    }];
    search::number_rows(&source, 0, 80, &mut hits);
    assert_eq!(hits[0].visual_row, None, "a count that cannot be read must leave the row out");

    // A layout of another snapshot (a cut moved the base) is not used either.
    search::number_rows(&source, 7, 80, &mut hits);
    assert_eq!(hits[0].visual_row, None);
}
