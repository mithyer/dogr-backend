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
    let (styles, links, out) = encode(&rows);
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
    let (_, _, out) = encode(&rows);
    assert_eq!(out[0].runs.len(), 1);
    assert_eq!(out[0].runs[0].text, "a你   b", "the cells jumped over were never written: spaces");
    assert_eq!(out[0].cells, 7, "a, two columns, three blanks, b");
}

#[test]
fn the_colors_of_the_background_and_the_underline_are_there_only_when_set() {
    let rows = paint(20, "\x1b[48;5;9;4:3;58;2;9;8;7mx\r\n", 1);
    let (styles, _, _) = encode(&rows);
    assert_eq!(styles[0].bg, Some(HistoryColor::Ansi(9)));
    assert_eq!(styles[0].uc, Some(HistoryColor::Rgb([9, 8, 7])));
    assert_eq!(styles[0].flags >> 8, 3, "curly underline");
    let json = serde_json::to_value(&styles[0]).unwrap();
    assert_eq!(json["fg"], "default");
    assert_eq!(json["bg"], serde_json::json!({"ansi": 9}));
    let plain = serde_json::to_value(&encode(&paint(5, "a\r\n", 1)).0[0]).unwrap();
    assert!(plain["bg"].is_null() && plain.get("uc").is_none(), "{plain}");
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

/// Audit #10: when the end edge's `sub_wrap` exceeds a line's last wrapped row (e.g. a selection anchored at a
/// narrower width then copied wider), `Selection::add` must take through the end of the row rather than clipping
/// to `to.col` (which returns `""` whenever `from.col > to.col`).
#[test]
fn selection_end_sub_wrap_past_line_selects_through_row_end() {
    let rows = paint(20, "0123456789\r\n", 1);
    assert_eq!(rows.len(), 1);
    let got = copy(&rows, edge(0, 0, 5), edge(0, 1, 0));
    assert_eq!(got, "56789", "end edge past line's last sub_wrap clipped to to.col=0 instead of row end");
}
