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
fn at_one_column_every_character_has_a_row_of_its_own() {
    // A one-column terminal drops a wide character and cuts a joined one apart; the rows at 1 keep them whole instead,
    // a wide one with its spacer, so nothing of the text is lost (Audit #14).
    let line = stored(3, 40, "a你🇯🇵b\r\n");
    let rows = reflow(&[line, stored(4, 40, "\r\n")], 1);
    assert_eq!(texts(&rows), ["a", "你", "🇯🇵", "b", ""]);
    assert_eq!(rows[1].cells.len(), 2, "a wide character keeps its spacer");
    let at: Vec<_> = rows.iter().map(|r| (r.seq, r.sub_wrap, r.wrapped_next)).collect();
    assert_eq!(at, [(3, 0, true), (3, 1, true), (3, 2, true), (3, 3, false), (4, 0, false)]);
    // A wide character that did not fit at 2 columns left a filler behind: it is no row of its own.
    assert_eq!(texts(&reflow(&[stored(0, 40, "a你\r\n")], 1)), ["a", "你"]);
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

#[test]
fn a_byte_is_in_the_row_that_holds_its_character() {
    // Plain text: four to a row.
    let line = stored(1, 40, "abcdefghij\r\n");
    let rows: Vec<_> = (0..10).map(|b| sub_wrap_of(&line, 4, b)).collect();
    assert_eq!(rows, [0, 0, 0, 0, 1, 1, 1, 1, 2, 2].map(Some));
    assert_eq!(sub_wrap_of(&line, 4, 10), None, "past the text");
    // A wide character that does not fit moves to the next row, and its bytes are three, not one.
    let line = stored(2, 40, "ab\u{4f60}\u{597d}cd\r\n");
    let at = |byte| sub_wrap_of(&line, 3, byte);
    assert_eq!([at(0), at(1), at(2), at(5), at(8), at(9)], [0, 0, 1, 2, 2, 3].map(Some));
    // A control character is painted as one space, whatever its bytes: the text after it is still found.
    let mut line = stored(3, 40, "a b\r\n");
    line.text = "a\u{85}b".into();
    assert_eq!([sub_wrap_of(&line, 2, 1), sub_wrap_of(&line, 2, 3)], [Some(0), Some(1)]);
    // A joined group takes one cell.
    let line = stored(4, 40, "ae\u{301}b\r\n");
    assert_eq!([sub_wrap_of(&line, 2, 0), sub_wrap_of(&line, 2, 4)], [Some(0), Some(1)]);
    // Characters the terminal puts in no cell (a lone combining mark, a zero-width space) leave the rows without
    // them: the walk would drift, so no row is told.
    for text in ["\u{301}a", "a\u{200b}b"] {
        let mut line = stored(5, 40, "x\r\n");
        line.text = text.into();
        for byte in [0, text.len() - 1] {
            assert_eq!(sub_wrap_of(&line, 5, byte), None, "{text:?} byte {byte}");
        }
    }
}

/// Audit #9 (unit): `reflow` always paints into a fresh Ghostty terminal with DEC mode 2027 (grapheme clustering)
/// enabled. When the source terminal had mode 2027 disabled (`\x1b[?2027l`, e.g. tmux or legacy TUIs), `reflow`
/// and `stored_height` disagree on the row count of ZWJ emojis, skin-tone sequences, flags, VS16, and Indic clusters.
#[test]
fn reflow_and_stored_height_agree_when_source_disabled_mode_2027() {
    use crate::history::metrics::stored_height;

    let samples = [
        ("zwj_family", "aa👨‍👩‍👧‍👦bb"),
        ("skin_tone", "aa👍🏽bb"),
        ("flag_us", "aa🇺🇸bb"),
        ("vs16_heart", "aa❤️bb"),
        ("devanagari", "aaक्षbb"),
    ];
    let mut mismatches = Vec::new();
    for (name, sample) in samples {
        let mut screen = Terminal::new(80, 10, 64 * 1024);
        // The line is read the way the core reads it, so it carries what the extractor says of the mode.
        let mut extractor = crate::history::Extractor::new(&mut screen).unwrap();
        screen.write(b"\x1b[?2027l");
        screen.write(sample.as_bytes());
        screen.write(b"\r\n");
        let mut read = Vec::new();
        extractor.finish(&mut screen, &mut |line| read.push(line));
        let l = read.remove(0);
        assert_eq!(l.flags & flags::NO_CLUSTER, flags::NO_CLUSTER, "{name}: the line says clustering was off");
        let s = Stored {
            seq: 0,
            flags: l.flags,
            display_cols: l.display_cols,
            text: String::from_utf8(l.text).unwrap(),
            style: l.style,
        };
        for cols in [2u16, 3, 4, 5] {
            let got_reflow = reflow(std::slice::from_ref(&s), cols).len();
            let got_height = stored_height(&s, cols) as usize;
            if got_reflow != got_height {
                mismatches.push(format!("{name} cols={cols}: reflow={got_reflow} vs stored_height={got_height}"));
            }
        }
    }
    assert!(mismatches.is_empty(), "reflow vs stored_height disagreed:\n{}", mismatches.join("\n"));
}
