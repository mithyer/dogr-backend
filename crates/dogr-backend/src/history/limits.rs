//! The global disk limit: when all terminals together keep more history than allowed, which segments go.
//!
//! The per-terminal limit lives in the writer (`Options::disk_bytes`). This is the second one, over every terminal's
//! folder, judged from outside: [`plan`] decides, [`trim`] lists the folders and does what the plan says.

use super::History;
use super::store;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

/// One terminal's history folder, as the global limit sees it.
pub struct Owner {
    /// The terminal's history folder.
    pub dir: PathBuf,
    /// The terminal still runs: its segments go after those of finished ones.
    pub live: bool,
    /// The open history of a terminal being written. Its writer owns the files, so it is asked to evict; a folder
    /// without one has no writer and is cleaned directly.
    pub history: Option<Arc<History>>,
}

/// One segment, as [`plan`] sees it.
pub struct Seg {
    /// Index of the [`Owner`] it belongs to.
    pub owner: usize,
    /// `start_seq` of the segment.
    pub start: u64,
    /// Bytes its files take.
    pub bytes: u64,
    /// Its terminal still runs.
    pub live: bool,
    /// When it was last written.
    pub modified: SystemTime,
}

/// Decide what to delete so that the segments hold at most `limit` bytes.
///
/// Segments of finished terminals go before those of live ones, the least recently written first. The newest segment
/// of every terminal stays whatever the limit, so no terminal loses its latest output.
///
/// * `segs` - every segment of every owner.
/// * `limit` - the most bytes all segments together may hold.
///
/// Returns `(owner, seq)` pairs: delete the owner's whole segments that start before `seq`. Owners that lose nothing
/// are not listed.
// TEST: history/limits.rs[tests::finished_terminals_go_first_then_the_least_recently_written]
pub fn plan(segs: &[Seg], limit: u64) -> Vec<(usize, u64)> {
    let mut total: u64 = segs.iter().map(|s| s.bytes).sum();
    // The newest segment of each owner is the one with the highest start.
    let mut newest = std::collections::HashMap::new();
    for s in segs {
        let top: &mut u64 = newest.entry(s.owner).or_insert(s.start);
        *top = (*top).max(s.start);
    }
    let mut candidates: Vec<&Seg> = segs.iter().filter(|s| newest[&s.owner] != s.start).collect();
    candidates.sort_by_key(|s| (s.live, s.modified, s.start));
    let mut before: std::collections::BTreeMap<usize, u64> = std::collections::BTreeMap::new();
    for s in candidates {
        if total <= limit {
            break;
        }
        total -= s.bytes;
        // Eviction takes a whole prefix, so deleting this segment also deletes the older ones of its terminal.
        let seq = before.entry(s.owner).or_insert(0);
        *seq = (*seq).max(s.start + 1);
    }
    before.into_iter().collect()
}

/// Bring all the given histories under `limit` bytes together.
///
/// * `owners` - every terminal's history folder.
/// * `limit` - the most bytes all of them may hold.
///
/// Does the disk work of a pass, so call it off the async threads. Problems are written to stderr and skipped: one
/// unreadable folder must not stop the others from being trimmed.
// TEST: history/limits.rs[tests::a_pass_trims_open_and_closed_histories]
pub fn trim(owners: &[Owner], limit: u64) {
    let mut segs = Vec::new();
    for (i, owner) in owners.iter().enumerate() {
        match store::segments(&owner.dir) {
            Ok(found) => segs.extend(found.into_iter().map(|s| Seg {
                owner: i,
                start: s.start,
                bytes: s.bytes,
                live: owner.live,
                modified: s.modified,
            })),
            Err(e) => report(&owner.dir, &e),
        }
    }
    for (i, before) in plan(&segs, limit) {
        let owner = &owners[i];
        match &owner.history {
            Some(history) => history.evict_before(before),
            None => {
                if let Err(e) = store::evict_dir_before(&owner.dir, before) {
                    report(&owner.dir, &e);
                }
            }
        }
    }
}

fn report(dir: &std::path::Path, e: &io::Error) {
    let _ = writeln!(io::stderr(), "core: history not trimmed in {}: {e}", dir.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn seg(owner: usize, start: u64, age: u64, live: bool) -> Seg {
        Seg { owner, start, bytes: 10, live, modified: SystemTime::UNIX_EPOCH + Duration::from_secs(age) }
    }

    #[test]
    fn finished_terminals_go_first_then_the_least_recently_written() {
        // Owner 0 is finished, owner 1 runs. Each has an old segment and a newest one; owner 2 has a single segment.
        let segs =
            [seg(0, 0, 5, false), seg(0, 10, 6, false), seg(1, 0, 1, true), seg(1, 5, 9, true), seg(2, 0, 0, false)];
        assert!(plan(&segs, 50).is_empty(), "within the limit nothing goes");
        // 50 bytes held, 30 allowed: two segments must go. The finished terminal's old one is first although the
        // live one's is older; then the live one's. Newest segments and owner 2's only one stay.
        assert_eq!(plan(&segs, 30), [(0, 1), (1, 1)]);
        // Even a limit of nothing leaves every terminal its newest segment.
        assert_eq!(plan(&segs, 0), [(0, 1), (1, 1)]);
    }

    #[test]
    fn a_pass_trims_open_and_closed_histories() {
        use crate::history::{Line, Options, Store};
        let root = crate::test_tmp().join(format!("dgrn-limits-{}", crate::platform::random_hex()));
        let opts = Options { segment_bytes: 60, ..Options::default() };
        let line =
            |n: usize| Line { text: format!("line {n:04}").into_bytes(), style: Vec::new(), display_cols: 9, flags: 0 };
        let fill = |name: &str| {
            let dir = root.join(name);
            let mut store = Store::open(&dir, &opts).unwrap();
            let lines: Vec<Line> = (0..20).map(line).collect();
            store.append(&lines.iter().collect::<Vec<_>>()).unwrap();
            dir
        };
        let (closed, open) = (fill("closed"), fill("open"));
        let history = Arc::new(History::open(&open, opts.clone()).unwrap());
        let before = [store::segments(&closed).unwrap().len(), store::segments(&open).unwrap().len()];
        assert!(before.iter().all(|n| *n > 3), "{before:?}");

        let owners = [
            Owner { dir: closed.clone(), live: false, history: None },
            Owner { dir: open.clone(), live: true, history: Some(history.clone()) },
        ];
        trim(&owners, 0);

        // The closed folder is cleaned on the spot, the open one by its writer, which keeps counting from where it was.
        assert_eq!(store::segments(&closed).unwrap().len(), 1);
        let end = history.next_seq();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while history.first_seq() == 0 {
            assert!(std::time::Instant::now() < until, "the writer never evicted");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(store::segments(&open).unwrap().len(), 1);
        assert_eq!(history.next_seq(), end);
        assert!(history.visible_from() < end);
        std::fs::remove_dir_all(&root).ok();
    }
}
