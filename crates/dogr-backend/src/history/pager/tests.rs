use super::*;

/// Stored lines `base..base + n`: line `k` is `L<k>` followed by `k % 4 * 5` letters, so heights differ at every width.
struct Corpus {
    base: u64,
    lines: Vec<Stored>,
}

impl Corpus {
    fn new(base: u64, n: u64) -> Corpus {
        let lines = (base..base + n)
            .map(|k| {
                let text = format!("L{k}{}", "x".repeat((k % 4 * 5) as usize));
                Stored { seq: k, flags: 0, display_cols: text.len() as u32, text, style: Vec::new() }
            })
            .collect();
        Corpus { base, lines }
    }
    fn bounds(&self) -> Bounds {
        Bounds { base: self.base, end: self.base + self.lines.len() as u64 }
    }
    /// Every row of every line at `cols`, the oracle the pages are compared with.
    fn rows(&self, cols: u16) -> Vec<VisualRow> {
        reflow(&self.lines, cols)
    }
}

impl Lines for Corpus {
    fn read(&self, from: u64, to: u64) -> io::Result<Vec<Stored>> {
        assert!(from >= self.base && to <= self.base + self.lines.len() as u64, "read {from}..{to} outside the lines");
        Ok(self.lines[(from - self.base) as usize..(to - self.base) as usize].to_vec())
    }
}

/// The (line, row of the line) of every row of a page.
fn ids(rows: &[VisualRow]) -> Vec<(u64, u32)> {
    rows.iter().map(|r| (r.seq, r.sub_wrap)).collect()
}

fn index(all: &[VisualRow], a: Anchor) -> usize {
    all.iter().position(|r| (r.seq, r.sub_wrap) == (a.seq, a.sub_wrap)).expect("anchor is a row")
}

#[test]
fn before_after_and_around_are_the_slices_of_one_full_layout_at_every_width_and_limit() {
    let c = Corpus::new(100, 12);
    for cols in [1u16, 3, 5, 7, 80] {
        let all = c.rows(cols);
        for limit in [1usize, 2, 5, 40] {
            for p in 0..all.len() {
                let at = Anchor { seq: all[p].seq, sub_wrap: all[p].sub_wrap };
                let ctx = format!("cols {cols} limit {limit} row {p}");
                let page = page(&c, c.bounds(), cols, limit, At::Before(at)).unwrap();
                let from = p.saturating_sub(limit);
                assert_eq!(ids(&page.rows), ids(&all[from..p]), "before, {ctx}");
                assert_eq!((page.more_before, page.more_after, page.clamped), (from > 0, true, false), "{ctx}");

                let page = page_after(&c, cols, limit, at);
                let end = (p + 1 + limit).min(all.len());
                assert_eq!(ids(&page.rows), ids(&all[(p + 1).min(all.len())..end]), "after, {ctx}");
                assert_eq!((page.more_before, page.more_after), (true, end < all.len()), "{ctx}");

                let page = page_around(&c, cols, limit, at);
                let start = p.saturating_sub(limit / 2).min(all.len().saturating_sub(limit));
                let end = (start + limit).min(all.len());
                assert_eq!(ids(&page.rows), ids(&all[start..end]), "around, {ctx}");
                assert_eq!((page.more_before, page.more_after), (start > 0, end < all.len()), "{ctx}");
                assert!(
                    page.rows.iter().any(|r| (r.seq, r.sub_wrap) == (at.seq, at.sub_wrap)),
                    "it holds the anchor, {ctx}"
                );
            }
        }
    }
}

fn page_after(c: &Corpus, cols: u16, limit: usize, at: Anchor) -> Page {
    page(c, c.bounds(), cols, limit, At::After(at)).unwrap()
}

fn page_around(c: &Corpus, cols: u16, limit: usize, at: Anchor) -> Page {
    page(c, c.bounds(), cols, limit, At::Around(at)).unwrap()
}

#[test]
fn the_tail_is_the_newest_rows_and_scroll_up_moves_its_bottom_up_by_rows() {
    let c = Corpus::new(0, 9);
    let all = c.rows(6);
    let tail =
        |up: u64, limit: usize| page(&c, c.bounds(), 6, limit, At::Tail { scroll_up: up, scroll_cols: 6 }).unwrap();
    let page = tail(0, 4);
    assert_eq!(ids(&page.rows), ids(&all[all.len() - 4..]));
    assert_eq!((page.more_before, page.more_after), (true, false));
    for up in [1usize, 2, 5, 9] {
        let page = tail(up as u64, 3);
        let bottom = all.len() - 1 - up;
        assert_eq!(ids(&page.rows), ids(&all[bottom - 2..=bottom]), "scrolled up {up}");
        assert!(page.more_after, "scrolled up {up}");
    }
    let page = tail(1000, 3);
    assert_eq!(ids(&page.rows), ids(&all[..1]), "scrolled past the top: the oldest row, and the only one above it");
    assert_eq!((page.more_before, page.more_after), (false, true));
    assert!(tail(0, 1000).rows.len() == all.len() && !tail(0, 1000).more_before);
}

#[test]
fn a_tail_scrolled_at_another_width_lands_on_the_same_text() {
    let c = Corpus::new(0, 40);
    let (scroll_cols, cols) = (8u16, 20u16);
    let there = c.rows(scroll_cols);
    for up in 0..there.len() as u64 {
        let target = &there[there.len() - 1 - up as usize];
        let page = page(&c, c.bounds(), cols, 3, At::Tail { scroll_up: up, scroll_cols }).unwrap();
        let bottom = page.rows.last().unwrap();
        if up == 0 {
            let newest = c.rows(cols);
            assert_eq!(ids(&[bottom.clone()]), ids(&newest[newest.len() - 1..]), "no scroll is the very end");
            continue;
        }
        assert_eq!(bottom.seq, target.seq, "up {up}");
        // The target's first column in its line must be inside the bottom row's columns.
        let starts = u32::from(scroll_cols) * target.sub_wrap;
        let covers = u32::from(cols) * bottom.sub_wrap..u32::from(cols) * (bottom.sub_wrap + 1);
        assert!(covers.contains(&starts), "up {up}: column {starts} is not in {covers:?}");
    }
}

#[test]
fn an_anchor_below_the_base_is_clamped_to_the_oldest_row_and_says_so() {
    let c = Corpus::new(100, 6);
    let all = c.rows(5);
    let gone = Anchor { seq: 3, sub_wrap: 2 };
    let before = page(&c, c.bounds(), 5, 4, At::Before(gone)).unwrap();
    assert_eq!((before.rows.len(), before.more_before, before.clamped), (0, false, true));
    let after = page_after(&c, 5, 4, gone);
    assert_eq!(ids(&after.rows), ids(&all[..4]), "the oldest row is the first one after what was lost");
    assert_eq!((after.more_before, after.more_after, after.clamped), (false, true, true));
    let around = page_around(&c, 5, 4, gone);
    assert_eq!(ids(&around.rows), ids(&all[..4]));
    assert!(around.clamped && !around.more_before);
    let live = page_after(&c, 5, 4, Anchor { seq: 100, sub_wrap: 0 });
    assert!(!live.clamped);
}

#[test]
fn an_anchor_past_the_end_has_nothing_after_it_and_a_long_sub_wrap_is_the_lines_last_row() {
    let c = Corpus::new(0, 5);
    let all = c.rows(4);
    let beyond = Anchor { seq: 99, sub_wrap: 0 };
    let after = page_after(&c, 4, 3, beyond);
    assert_eq!((after.rows.len(), after.more_after, after.more_before), (0, false, true));
    let before = page(&c, c.bounds(), 4, 3, At::Before(beyond)).unwrap();
    assert_eq!(ids(&before.rows), ids(&all[all.len() - 3..]));
    assert!(!before.more_after);
    let last = Anchor { seq: 3, sub_wrap: 1000 };
    let page = page(&c, c.bounds(), 4, 2, At::Before(last)).unwrap();
    let at = all.iter().rposition(|r| r.seq == 3).unwrap();
    assert_eq!(ids(&page.rows), ids(&all[at - 2..at]), "rows before the last row of line 3");
}

#[test]
fn no_lines_make_an_empty_page() {
    let c = Corpus::new(7, 0);
    for at in [
        At::Before(Anchor { seq: 7, sub_wrap: 0 }),
        At::After(Anchor { seq: 7, sub_wrap: 0 }),
        At::Tail { scroll_up: 3, scroll_cols: 4 },
    ] {
        let page = page(&c, c.bounds(), 4, 5, at).unwrap();
        assert_eq!((page.rows.len(), page.more_before, page.more_after), (0, false, false));
    }
}
