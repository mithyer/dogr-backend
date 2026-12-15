use super::*;
use crate::history::line::encode;
use ghostty_vt::{Color, STYLE_BOLD, Terminal};

/// The stored form of what `output` paints on the first row(s) of a terminal `cols` wide.
fn stored(seq: u64, cols: u16, output: &str) -> Stored {
    let mut screen = Terminal::new(cols, 4, 1 << 20);
    screen.write(output.as_bytes());
    let mut rows = vec![screen.read_row(0).unwrap()];
    while rows.last().unwrap().wrap {
        rows.push(screen.read_row(rows.len() as u32).unwrap());
    }
    let line = encode(&rows);
    Stored {
        seq,
        flags: line.flags,
        display_cols: line.display_cols,
        text: String::from_utf8(line.text).unwrap(),
        style: line.style,
    }
}

/// The text of each row, without the filler cells.
fn texts(rows: &[VisualRow]) -> Vec<String> {
    rows.iter().map(|r| r.cells.iter().map(|c| c.text.as_str()).collect()).collect()
}

#[test]
fn a_long_line_wraps_into_rows_that_know_their_line_and_their_place_in_it() {
    let rows = reflow(&[stored(7, 40, "abcdefghij\r\n"), stored(8, 40, "xy\r\n")], 4);
    assert_eq!(texts(&rows), ["abcd", "efgh", "ij", "xy"]);
    let at: Vec<_> = rows.iter().map(|r| (r.seq, r.sub_wrap, r.wrapped_next)).collect();
    assert_eq!(at, [(7, 0, true), (7, 1, true), (7, 2, false), (8, 0, false)]);
}

#[test]
fn a_blank_line_is_one_empty_row_and_no_lines_are_no_rows() {
    let rows = reflow(&[stored(0, 10, "a\r\n"), stored(1, 10, "\r\n"), stored(2, 10, "\r\n")], 10);
    assert_eq!(rows.iter().map(|r| (r.seq, r.cells.len())).collect::<Vec<_>>(), [(0, 1), (1, 0), (2, 0)]);
    assert!(reflow(&[], 10).is_empty());
}

#[test]
fn a_wide_character_that_does_not_fit_moves_to_the_next_row() {
    // Five wide characters are ten columns, but at five columns they take three rows, not two.
    let rows = reflow(&[stored(0, 20, "你好啊世界\r\n")], 5);
    assert_eq!(texts(&rows), ["你好", "啊世", "界"]);
    assert_eq!(rows.iter().map(|r| r.wrapped_next).collect::<Vec<_>>(), [true, true, false]);
    assert_eq!(reflow(&[stored(0, 20, "你好啊世界\r\n")], 10).len(), 1);
}

#[test]
fn colors_underline_colors_and_links_survive_a_reflow_at_another_width() {
    let paint =
        "\x1b[1;4:3;58;2;9;8;7;38;5;2;48;2;1;2;3mhello\x1b[0m \x1b]8;;http://x.test/a\x07link\x1b]8;;\x07 end\r\n";
    let rows = reflow(&[stored(0, 40, paint)], 8);
    assert_eq!(texts(&rows), ["hello li", "nk end"]);
    let first = &rows[0].cells[0];
    assert_eq!(first.style.flags & STYLE_BOLD, STYLE_BOLD);
    assert_eq!(first.style.flags >> 8 & 7, 3, "curly underline");
    assert_eq!(first.style.underline_color, Color::Rgb(9, 8, 7), "SGR 58");
    assert_eq!((first.style.fg, first.style.bg), (Color::Palette(2), Color::Rgb(1, 2, 3)));
    assert_eq!(rows[0].cells[6].link.as_deref(), Some("http://x.test/a"));
    assert_eq!(rows[1].cells[1].link.as_deref(), Some("http://x.test/a"), "the link goes on in the next row");
    assert_eq!(rows[1].cells[2].link, None);
}

#[test]
fn a_corrupt_style_blob_still_shows_the_text_and_a_control_character_never_acts() {
    let line = Stored { seq: 0, flags: 0, display_cols: 5, text: "ab\x1b[2Jcd".into(), style: b"\xff\xff".to_vec() };
    assert_eq!(texts(&reflow(&[line], 20)), ["ab [2Jcd"]);
}
