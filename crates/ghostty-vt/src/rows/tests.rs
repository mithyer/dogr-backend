use super::*;

/// The text of a row without spacer cells and without trailing blanks.
fn text(row: &Row) -> String {
    let all: String = row
        .cells
        .iter()
        .filter(|c| !matches!(c.wide, Wide::SpacerTail | Wide::SpacerHead))
        .map(|c| if c.text.is_empty() { " " } else { c.text.as_str() })
        .collect();
    all.trim_end().to_string()
}

fn lines(t: &Terminal, rows: std::ops::Range<u32>) -> Vec<String> {
    rows.map(|y| text(&t.read_row(y).expect("row"))).collect()
}

#[test]
fn a_tracked_row_follows_its_text_through_scrolling_and_reflow() {
    let mut t = Terminal::new(10, 3, 1 << 20);
    t.write(b"alpha\r\nbeta\r\ngamma");
    let beta = t.track_row(1).unwrap();
    assert_eq!(t.tracked_row(&beta), Some(1));
    t.write(b"\r\ndelta\r\nepsilon\r\nzeta");
    assert_eq!(t.tracked_row(&beta), Some(1), "scrolling does not move a row counted from the top of scrollback");
    assert_eq!(text(&t.read_row(1).unwrap()), "beta");
    t.resize(3, 3);
    let y = t.tracked_row(&beta).unwrap();
    let row = t.read_row(y).unwrap();
    assert!(text(&row).starts_with("bet") && row.wrap, "{:?} wrapped after a narrower reflow", text(&row));
    t.move_tracked(&beta, 0);
    assert_eq!(t.tracked_row(&beta), Some(0));
}

#[test]
fn a_row_that_scrolled_out_of_the_scrollback_limit_is_reported_lost() {
    let mut t = Terminal::new(10, 3, 1 << 14);
    t.write(b"first\r\n");
    let first = t.track_row(0).unwrap();
    for i in 0..20_000 {
        t.write(format!("line {i}\r\n").as_bytes());
    }
    assert_eq!(t.tracked_row(&first), None);
    assert!(!t.move_tracked(&first, 1 << 30), "a row that does not exist cannot be tracked");
}

#[test]
fn a_full_reset_or_scrollback_erase_loses_the_tracked_row() {
    for reset in [b"\x1bc".as_slice(), b"\x1b[3J"] {
        let mut t = Terminal::new(10, 3, 1 << 20);
        t.write(b"a\r\nb\r\nc\r\nd\r\ne\r\n");
        let top = t.track_row(0).unwrap();
        assert_eq!(t.tracked_row(&top), Some(0));
        t.write(reset);
        assert_eq!(t.tracked_row(&top), None, "{reset:?}");
    }
}

#[test]
fn rows_read_back_with_wide_styled_and_linked_cells() {
    let mut t = Terminal::new(40, 3, 1 << 20);
    t.write("\x1b[31mred\x1b[0m 世界 \x1b[1;48;2;1;2;3mb\x1b[0m e\u{301} \x1b]8;;http://x.test/\x07ln\x1b]8;;\x07 \x1b[4:3;58;5;9mu".as_bytes());
    let row = t.read_row(0).unwrap();
    assert_eq!(text(&row), "red 世界 b e\u{301} ln u");
    let at = |i: usize| &row.cells[i];
    assert_eq!((at(0).text.as_str(), at(0).style.fg), ("r", Color::Palette(1)));
    assert_eq!(at(3).text, " ");
    assert_eq!((at(4).text.as_str(), at(4).wide), ("世", Wide::Wide));
    assert_eq!(at(5).wide, Wide::SpacerTail);
    assert_eq!(at(6).text, "界");
    let b = row.cells.iter().find(|c| c.text == "b").unwrap();
    assert_eq!((b.style.bg, b.style.flags & STYLE_BOLD != 0), (Color::Rgb(1, 2, 3), true));
    let accent = row.cells.iter().find(|c| c.text.contains('\u{301}')).unwrap();
    assert_eq!(accent.text, "e\u{301}", "a combining mark stays in its cell");
    let links: Vec<_> = row.cells.iter().filter_map(|c| c.link.as_deref()).collect();
    assert_eq!(links, ["http://x.test/", "http://x.test/"]);
    let u = row.cells.iter().find(|c| c.text == "u").unwrap();
    assert_eq!(u.style.underline_color, Color::Palette(9));
    assert_eq!(u.style.flags & STYLE_UNDERLINE_MASK, 3 << 8, "curly underline");
    assert_eq!(row.cells.len(), 17, "up to the last written cell, not all 40 columns");
    assert!(!row.wrap);
}

#[test]
fn rows_that_continue_into_the_next_are_marked_and_blank_background_cells_keep_their_color() {
    let mut t = Terminal::new(10, 4, 1 << 20);
    t.write(b"0123456789abcdefghij12\r\n\x1b[44m\x1b[2K\x1b[0m");
    let rows: Vec<_> = (0..4).map(|y| t.read_row(y).unwrap()).collect();
    assert_eq!((rows[0].wrap, rows[1].wrap, rows[2].wrap), (true, true, false));
    let cheap: Vec<_> = (0..5).map(|y| t.row_wraps(y)).collect();
    assert_eq!(cheap, [Some(true), Some(true), Some(false), Some(false), None], "the same flag without reading cells");
    assert_eq!((rows[0].wrap_continuation, rows[1].wrap_continuation, rows[2].wrap_continuation), (false, true, true));
    assert!(
        rows[3].cells.iter().all(|c| c.text.is_empty() && c.style.bg == Color::Palette(4)),
        "{:?}",
        rows[3].cells[0]
    );
    let mut t = Terminal::new(10, 2, 1 << 20);
    t.write(b"\x1b[48;2;9;8;7m\x1b[K");
    assert_eq!(t.read_row(0).unwrap().cells[9].style.bg, Color::Rgb(9, 8, 7));
    assert!(t.read_row(1).unwrap().cells.iter().all(|c| c.style == Style::default()));
}

// A row that ends its line stops at its last written cell: reading 80 blank cells of a short line is most of what
// the history costs. Cells that were never written inside the line, and every cell of a row that wraps, stay.
#[test]
fn a_row_ends_at_its_last_written_cell_unless_the_line_goes_on() {
    let mut t = Terminal::new(10, 5, 1 << 20);
    t.write(b"ab\r\n\x1b[3Cc\x1b[K\r\n \r\n0123456789abc");
    let width = |y| t.read_row(y).unwrap().cells.len();
    assert_eq!(width(0), 2, "short line");
    assert_eq!(width(1), 4, "the gap before `c` was never written but lies inside the line");
    assert_eq!(width(2), 1, "a space the program wrote is a written cell");
    assert_eq!((width(3), t.read_row(3).unwrap().wrap), (10, true), "a wrapped row keeps every cell");
    assert_eq!(width(4), 3);
    assert_eq!(text(&t.read_row(1).unwrap()), "   c");
    assert_eq!(t.read_row(5).map(|r| r.cells.len()), None, "past the last row");
}

#[test]
fn growing_the_screen_only_pulls_rows_back_from_scrollback_when_allowed() {
    for pull in [true, false] {
        let mut t = Terminal::new(10, 3, 1 << 20);
        t.set_resize_pull_scrollback(pull);
        t.write(b"1\r\n2\r\n3\r\n4\r\n5\r\n6");
        assert_eq!(t.scrollback_rows(), 3);
        t.resize(10, 6);
        assert_eq!(t.scrollback_rows(), if pull { 0 } else { 3 }, "pull = {pull}");
    }
}

#[test]
fn every_row_of_a_long_history_reads_the_same_as_the_formatter() {
    let mut t = Terminal::new(30, 5, 1 << 22);
    let mut expected = Vec::new();
    for i in 0..3000 {
        let line = format!("{i:04} \x1b[3{}mcolored\x1b[0m 世{}", i % 8, "x".repeat(i % 7));
        expected.push(format!("{i:04} colored 世{}", "x".repeat(i % 7)));
        t.write(format!("{line}\r\n").as_bytes());
    }
    let rows = t.scrollback_rows() + 5;
    assert_eq!(rows, 3001);
    assert_eq!(lines(&t, 0..3000), expected);
    assert!(t.read_row(rows).is_none(), "past the last row");
}

#[test]
fn text_from_a_row_down_joins_wrapped_rows_and_trims_blank_ends() {
    let mut t = Terminal::new(10, 3, 1 << 20);
    t.write(b"one\r\ntwo\r\n0123456789abcdefghij\r\nthree\r\nfour");
    // Scrollback holds one, two and the wrapped line's first row; the screen shows its tail, three and four.
    assert_eq!(t.scrollback_rows(), 3);
    assert_eq!(t.plain_text_from(1), "two\n0123456789abcdefghij\nthree\nfour");
    assert_eq!(t.plain_text_from(2), "0123456789abcdefghij\nthree\nfour");
    assert_eq!(t.plain_text_from(0), "one\ntwo\n0123456789abcdefghij\nthree\nfour");
    assert_eq!(t.plain_text_from(t.scrollback_rows() + 2), "four");
    assert_eq!(t.plain_text_from(t.scrollback_rows() + 3), "", "past the last row");
}

#[test]
fn the_cursor_row_is_counted_in_screen_rows() {
    let mut t = Terminal::new(10, 3, 1 << 20);
    assert_eq!(t.cursor_screen_row(), 0);
    t.write(b"a\r\nb");
    assert_eq!(t.cursor_screen_row(), 1);
    t.write(b"\r\nc\r\nd\r\ne");
    assert_eq!(t.scrollback_rows(), 2);
    assert_eq!(t.cursor_screen_row(), 2 + 2);
}
