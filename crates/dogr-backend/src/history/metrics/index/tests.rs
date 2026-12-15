use super::super::fixture::{Scratch, filled, mixed, small};
use super::super::stored_height;
use super::*;

#[test]
fn the_index_counts_what_a_stored_line_counts() {
    let scratch = Scratch::new();
    let history = filled(&scratch, small(), 1500, mixed);
    let lines = history.read(0, 1500).unwrap();
    let disk = history.disk_view();
    assert!(disk.starts.len() > 2, "the lines should span several segments");
    for (i, &seg) in disk.starts.iter().enumerate() {
        let end = disk.starts.get(i + 1).copied().unwrap_or(disk.end);
        let mut index = SegIndex::new(seg);
        index.extend(&disk.dir, end, end).unwrap();
        assert_eq!(index.len() as u64, end - seg);
        // The whole segment, and a range that starts in the middle of it, which has to find its place among the
        // wide lines.
        let (from, to) = (((end - seg) / 3) as usize, (end - seg) as usize);
        for cols in [2u16, 3, 5, 10, 40, 80] {
            let rows = |from: usize, to: usize| -> u64 {
                lines[(seg as usize + from)..(seg as usize + to)]
                    .iter()
                    .map(|l| u64::from(stored_height(l, cols)))
                    .sum()
            };
            assert_eq!(index.rows(0, to, cols), rows(0, to), "segment {seg} at {cols}");
            assert_eq!(index.rows(from, to, cols), rows(from, to), "segment {seg} from line {from} at {cols}");
        }
    }
}

#[test]
fn an_index_reads_up_to_what_was_asked_and_goes_on_from_there() {
    let scratch = Scratch::new();
    let history = filled(&scratch, small(), 1500, mixed);
    let disk = history.disk_view();
    let (seg, end) = (disk.starts[0], disk.starts[1]);
    let mut index = SegIndex::new(seg);
    index.extend(&disk.dir, seg + 10, end).unwrap();
    // A chunk is read at once, but never past what the caller said is on disk.
    assert!(index.len() >= 10 && index.len() as u64 <= end - seg);
    let before = index.len();
    index.extend(&disk.dir, seg + 5, end).unwrap();
    assert_eq!(index.len(), before, "nothing to read when it already reaches what was asked");
    index.extend(&disk.dir, end, end).unwrap();
    assert_eq!(index.len() as u64, end - seg);
    index.extend(&disk.dir, end + 50, end).unwrap();
    assert_eq!(index.len() as u64, end - seg, "never past the limit");
}

#[test]
fn the_cache_keeps_to_its_budget_and_drops_the_least_recently_used() {
    let cache = IndexCache::new(100);
    let grow = |slot: &Slot| {
        let mut index = slot.lock();
        index.cols.extend([1u32; 15]);
        slot.grew(&index);
    };
    let (a, b) = (cache.get(1, 0), cache.get(1, 100));
    grow(&a);
    grow(&b);
    assert_eq!(cache.used(), 120, "an index in use may be over the budget until the next lookup");
    // A third lookup brings the total over the budget: the oldest goes, the one asked for stays.
    let c = cache.get(1, 200);
    grow(&c);
    assert_eq!(cache.used(), 120);
    let again = cache.get(1, 300);
    assert_eq!(cache.used(), 60, "two went: the least recently used first, until it fit");
    assert_eq!(cache.get(1, 0).lock().len(), 0, "an evicted segment comes back empty, to be built again");
    drop((again, a, b, c));
    cache.forget(1);
    assert_eq!(cache.used(), 0);
}

#[test]
fn two_histories_never_share_an_index_even_when_their_segments_start_at_the_same_seq() {
    let cache = IndexCache::new(1 << 20);
    let (a, b) = (cache.get(1, 0), cache.get(2, 0));
    a.lock().cols.push(1);
    assert_eq!(b.lock().len(), 0);
    cache.forget(1);
    assert_eq!(cache.get(2, 0).lock().len(), 0);
    assert!(!Arc::ptr_eq(&a, &b));
}

/// Audit #21: `IndexCache::get` enforces the budget before `SegIndex::extend` grows the newly inserted slot, and
/// `Slot::grew` never evicts older entries, so sequential builds overshoot the budget and stay over it once idle.
#[test]
fn cache_stays_within_budget_after_extend_grows_slot() {
    let scratch = Scratch::new();
    let opts = crate::history::Options { segment_bytes: 12_000, ..small() };
    let history = filled(&scratch, opts, 3000, mixed);
    let view = history.disk_view();
    assert!(view.starts.len() >= 2, "expected multiple segments, got {:?}", view.starts);

    let (seg0, seg1) = (view.starts[0], view.starts[1]);
    let seg2 = view.starts.get(2).copied().unwrap_or(view.end);
    let seg0_bytes = ((seg1 - seg0) as usize) * 4;
    let seg1_bytes = ((seg2 - seg1) as usize) * 4;
    let budget = seg0_bytes.max(seg1_bytes) + 64;
    assert!(seg0_bytes + seg1_bytes > budget);

    let cache = IndexCache::new(budget);
    for (seg, limit) in [(seg0, seg1), (seg1, seg2)] {
        let slot = cache.get(1, seg);
        let mut idx = slot.lock();
        idx.extend(&view.dir, limit, limit).unwrap();
        slot.grew(&idx);
    }
    assert!(cache.used() <= budget, "cache used {} bytes after idle extend, over budget {budget}", cache.used());
}
