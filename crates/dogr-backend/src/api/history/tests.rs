//! The metrics call's states, and which finished terminals keep their history open for it.

use super::*;
use crate::history::Options;
use crate::history::metrics::{Config, INDEX_BYTES, IndexCache, fixture};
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
