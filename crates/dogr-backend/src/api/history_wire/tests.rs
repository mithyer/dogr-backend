use super::*;
use ghostty_vt::Terminal;

/// The first `n` rows of what `output` paints on a terminal `cols` wide, numbered as the rows of lines 5, 6, ...:
/// a row that does not wrap into the next ends its line.
fn paint(cols: u16, output: &str, n: u32) -> Vec<VisualRow> {
    let mut screen = Terminal::new(cols, 8, 1 << 20);
    screen.write(output.as_bytes());
    let (mut seq, mut sub_wrap) = (5, 0);
    (0..n)
        .map(|y| {
            let row = screen.read_row(y).unwrap();
            let out = VisualRow { seq, sub_wrap, wrapped_next: row.wrap, cells: row.cells };
            (seq, sub_wrap) = if row.wrap { (seq, sub_wrap + 1) } else { (seq + 1, 0) };
            out
        })
        .collect()
}

#[test]
fn equal_neighbors_make_one_run_and_each_style_and_link_is_listed_once() {
    let rows = paint(
        40,
        "\x1b[31;1mer\x1b[0mr\x1b[38;2;1;2;3mx\x1b[0m \x1b[31;1mer\x1b[0m\x1b]8;;http://a\x07link\x1b]8;;\x07!\r\n",
        1,
    );
    let (styles, links, out) = encode(&rows, false);
    assert_eq!(links, ["http://a"]);
    let runs: Vec<_> = out[0].runs.iter().map(|r| (r.text.as_str(), r.s, r.l)).collect();
    // `er` (red, bold) / `r` (default) / `x` (rgb) / ` ` (default) / `er` (red, bold again: the same style) / `link`
    // (default, a link) / `!` (the same style, no link: its own run).
    let want = [("er", 0, None), ("r", 1, None), ("x", 2, None), (" ", 1, None), ("er", 0, None)];
    assert_eq!(runs[..5], want);
    assert_eq!(runs[5..], [("link", 1, Some(0)), ("!", 1, None)]);
    assert_eq!(styles.len(), 3);
    assert_eq!((styles[0].fg, styles[0].flags), (HistoryColor::Ansi(1), 1));
    assert_eq!((styles[1].fg, styles[1].bg, styles[1].uc), (HistoryColor::Default, None, None));
    assert_eq!(styles[2].fg, HistoryColor::Rgb([1, 2, 3]));
    assert_eq!(out[0].cells, 12, "er r x space er link !");
}

#[test]
fn a_wide_character_is_one_character_of_two_columns_and_blank_cells_are_spaces() {
    let rows = paint(40, "a你\x1b[3Cb\r\n", 1);
    let (_, _, out) = encode(&rows, false);
    assert_eq!(out[0].runs.len(), 1);
    assert_eq!(out[0].runs[0].text, "a你   b", "the cells jumped over were never written: spaces");
    assert_eq!(out[0].cells, 7, "a, two columns, three blanks, b");
}

#[test]
fn the_colors_of_the_background_and_the_underline_are_there_only_when_set() {
    let rows = paint(20, "\x1b[48;5;9;4:3;58;2;9;8;7mx\r\n", 1);
    let (styles, _, _) = encode(&rows, false);
    assert_eq!(styles[0].bg, Some(HistoryColor::Ansi(9)));
    assert_eq!(styles[0].uc, Some(HistoryColor::Rgb([9, 8, 7])));
    assert_eq!(styles[0].flags >> 8, 3, "curly underline");
    let json = serde_json::to_value(&styles[0]).unwrap();
    assert_eq!(json["fg"], "default");
    assert_eq!(json["bg"], serde_json::json!({"ansi": 9}));
    let plain = serde_json::to_value(&encode(&paint(5, "a\r\n", 1), false).0[0]).unwrap();
    assert!(plain["bg"].is_null() && plain.get("uc").is_none(), "{plain}");
}

#[test]
fn a_plain_page_is_one_run_of_the_default_style_and_has_no_links() {
    let rows = paint(40, "\x1b[31;1mer\x1b[0mr \x1b]8;;http://a\x07link\x1b]8;;\x07\r\n", 1);
    let (styles, links, out) = encode(&rows, true);
    assert!(links.is_empty(), "{links:?}");
    assert_eq!(styles.len(), 1);
    assert_eq!((styles[0].fg, styles[0].bg, styles[0].uc, styles[0].flags), (HistoryColor::Default, None, None, 0));
    let runs: Vec<_> = out[0].runs.iter().map(|r| (r.text.as_str(), r.s, r.l)).collect();
    assert_eq!(runs, [("err link", 0, None)]);
    assert_eq!(out[0].cells, 8, "the cells are the same, only their paint is left out");
}

#[test]
fn a_rows_cost_counts_its_runs_its_text_and_its_links_and_a_plain_row_is_cheaper() {
    // `ab` (one run), `err` (red `er` then `r`: two runs) and a link `link` to `http://a` (8 bytes).
    let rows = paint(40, "ab\r\n\x1b[31mer\x1b[0mr\r\n\x1b]8;;http://a\x07link\x1b]8;;\x07\r\n", 3);
    assert_eq!(
        costs(&rows, false),
        [ROW_COST + RUN_COST + 2, ROW_COST + 2 * RUN_COST + 3, ROW_COST + RUN_COST + 4 + 8]
    );
    assert_eq!(costs(&rows, true), [ROW_COST + RUN_COST + 2, ROW_COST + RUN_COST + 3, ROW_COST + RUN_COST + 4]);
    assert!(costs(&[], false).is_empty());
}

#[test]
fn a_page_over_its_budget_keeps_the_rows_nearest_the_place_asked_for() {
    let c = [10, 20, 30, 40, 50];
    assert_eq!(fit(&c, Keep::Newest, 100), 3..5, "40 + 50, then 30 would make 120");
    assert_eq!(fit(&c, Keep::Oldest, 100), 0..4, "10 + 20 + 30 + 40 is exactly 100: it fits");
    assert_eq!(fit(&c, Keep::Around(2), 100), 0..4, "30, then 20 above, then 40 below, then 10 above");
    assert_eq!(fit(&c, Keep::Around(2), 90), 1..4, "30, 20, 40: the 10 above would make 100");
    assert_eq!(fit(&c, Keep::Newest, 1000), 0..5, "a page that fits is whole");
    assert_eq!(fit(&c, Keep::Around(9), 60), 4..5, "a center past the end is the last row");
}

#[test]
fn one_row_always_stays_and_no_rows_stay_none() {
    let c = [500, 600];
    assert_eq!(fit(&c, Keep::Newest, 1), 1..2);
    assert_eq!(fit(&c, Keep::Oldest, 1), 0..1);
    assert_eq!(fit(&c, Keep::Around(1), 1), 1..2);
    assert_eq!(fit(&[], Keep::Around(0), 100), 0..0);
}

/// `around` keeps "as many rows above the one it is centered on as below it" (api.md 4.3). A row below that is too dear
/// to keep must not leave its share of the budget to the rows above: that page is all of the past and none of what
/// came after the row asked for.
// TEST target for api/history_wire.rs[fit]
#[test]
fn an_around_page_keeps_as_many_rows_above_as_below_when_one_side_is_too_dear() {
    // Row 5 is the one asked for; the row below it costs 500 and does not fit, the two after it cost 10 each.
    let c = [10, 10, 10, 10, 10, 10, 500, 10, 10];
    let kept = fit(&c, Keep::Around(5), 100);
    let (above, below) = (5 - kept.start, kept.end - 1 - 5);
    // Both sides still have rows, so they differ by at most one row (the side above is filled first).
    assert!(below <= above && above <= below + 1, "{above} rows above and {below} below: {kept:?}");
}

/// A viewer that raises its budget keeps every row it had: the page of a bigger budget holds the page of a smaller one.
/// A greedy fill breaks this on `around`, where a row too dear for the side above lets the side below take the budget
/// and the next budget up does the opposite.
// TEST target for api/history_wire.rs[fit]
#[test]
fn a_bigger_budget_never_drops_a_row_a_smaller_one_kept() {
    for c in [&[50, 10, 30][..], &[10, 50, 10, 30, 10], &[30, 10, 90, 10, 10]] {
        for keep in [Keep::Newest, Keep::Oldest, Keep::Around(1), Keep::Around(2)] {
            let mut last = fit(c, keep, 1);
            for max in 2..=250 {
                let now = fit(c, keep, max);
                assert!(
                    now.start <= last.start && last.end <= now.end,
                    "{c:?} {keep:?}: {max} bytes gives {now:?} after {last:?}"
                );
                last = now;
            }
        }
    }
}

fn edge(seq: u64, sub_wrap: u32, col: u32) -> Edge {
    Edge { seq, sub_wrap, col }
}

fn copy(rows: &[VisualRow], a: Edge, b: Edge) -> String {
    let mut selection = Selection::new(a, b);
    selection.add(rows);
    selection.text()
}

#[test]
fn rows_of_a_line_join_and_lines_are_split_and_the_ends_are_cut_at_their_columns() {
    // Line 5 is `abcdefghij` (rows `abcd`, `efgh`, `ij`), line 6 is `xy`, line 7 is empty, line 8 is `end`.
    let rows = paint(4, "abcdefghij\r\nxy\r\n\r\nend\r\n", 6);
    assert_eq!(rows.len(), 6);
    assert_eq!(copy(&rows, edge(5, 0, 0), edge(8, 0, 9)), "abcdefghij\nxy\n\nend");
    assert_eq!(copy(&rows, edge(5, 0, 2), edge(5, 2, 0)), "cdefghi");
    assert_eq!(copy(&rows, edge(5, 1, 1), edge(6, 0, 0)), "fghij\nx");
    assert_eq!(copy(&rows, edge(6, 0, 1), edge(6, 0, 1)), "y");
    assert_eq!(copy(&rows, edge(7, 0, 0), edge(8, 0, 0)), "\ne");
}

#[test]
fn an_end_before_the_start_is_swapped_and_a_row_past_the_end_of_its_line_is_its_last_row() {
    let rows = paint(4, "abcdefghij\r\nxy\r\n", 4);
    assert_eq!(copy(&rows, edge(6, 0, 1), edge(5, 1, 2)), "ghij\nxy", "swapped");
    assert_eq!(copy(&rows, edge(5, 0, 0), edge(5, 99, 99)), "abcdefghij", "row 99 of line 5 is its last row");
    assert_eq!(copy(&rows, edge(5, 99, 1), edge(6, 0, 9)), "j\nxy", "a start on the last row");
    assert_eq!(copy(&rows, edge(9, 0, 0), edge(9, 0, 5)), "", "no such line: nothing");
}

#[test]
fn a_wide_character_is_taken_whole_when_either_of_its_columns_is_selected() {
    let rows = paint(10, "a你b好c\r\n", 1);
    // Columns: a0 你1-2 b3 好4-5 c6.
    assert_eq!(copy(&rows, edge(5, 0, 1), edge(5, 0, 1)), "你");
    assert_eq!(copy(&rows, edge(5, 0, 2), edge(5, 0, 2)), "你");
    assert_eq!(copy(&rows, edge(5, 0, 2), edge(5, 0, 4)), "你b好");
    assert_eq!(copy(&rows, edge(5, 0, 3), edge(5, 0, 3)), "b");
}

#[test]
fn a_selection_collected_batch_by_batch_is_the_same_as_one_collected_at_once() {
    let all = paint(4, "abcdefghij\r\nxy\r\nend\r\n", 5);
    let mut selection = Selection::new(edge(5, 1, 0), edge(7, 0, 9));
    // The lines are laid out apart: 5 (3 rows), 6 and 7.
    selection.add(&all[..3]);
    selection.add(&all[3..4]);
    selection.add(&all[4..]);
    assert_eq!(selection.text(), copy(&all, edge(5, 1, 0), edge(7, 0, 9)));
}
