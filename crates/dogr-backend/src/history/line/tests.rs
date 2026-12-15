use super::*;
use ghostty_vt::Terminal;

/// The rows of a fresh terminal after `output`, from row `first` for `count` rows.
fn rows_of(cols: u16, output: &str, first: u32, count: u32) -> Vec<Row> {
    let mut t = Terminal::new(cols, 6, 1 << 20);
    t.write(output.as_bytes());
    (first..first + count).map(|y| t.read_row(y).unwrap()).collect()
}

fn text(line: &Line) -> &str {
    std::str::from_utf8(&line.text).unwrap()
}

#[test]
fn a_plain_line_trims_trailing_blanks_and_has_no_style_blob() {
    let line = encode(&rows_of(30, "hello world   \r\n", 0, 1));
    assert_eq!(text(&line), "hello world");
    assert_eq!((line.display_cols, line.flags), (11, 0));
    assert!(line.style.is_empty(), "one default run needs no blob");
    let d = decode(&line.style, text(&line), false).unwrap();
    assert_eq!(d.runs, [Run { bytes: 11, style: Style::default(), link: None }]);
}

#[test]
fn a_blank_row_is_an_empty_line() {
    let line = encode(&rows_of(10, "a\r\n\r\n", 1, 1));
    assert_eq!((text(&line), line.display_cols, line.flags, line.style.len()), ("", 0, flags::EMPTY, 0));
    assert!(decode(&line.style, "", false).unwrap().runs.is_empty());
}

#[test]
fn colors_links_and_wide_cells_round_trip_through_the_style_blob() {
    let line = encode(&rows_of(
        40,
        "\x1b[31mred\x1b[0m 世界 \x1b]8;;http://x.test/\x07ln\x1b]8;;\x07\x1b[1;4:3;58;5;9;48;2;1;2;3mB\x1b[0m",
        0,
        1,
    ));
    assert_eq!(text(&line), "red 世界 lnB");
    assert_eq!((line.display_cols, line.flags), (12, flags::HAS_WIDE));
    let d = decode(&line.style, text(&line), true).unwrap();
    assert_eq!(d.runs.iter().map(|r| r.bytes).sum::<usize>(), text(&line).len());
    assert_eq!(d.runs[0], Run { bytes: 3, style: Style { fg: Color::Palette(1), ..Style::default() }, link: None });
    let linked: Vec<_> = d.runs.iter().filter(|r| r.link.is_some()).collect();
    assert_eq!((linked.len(), linked[0].bytes, linked[0].link.as_deref()), (1, 2, Some("http://x.test/")));
    let last = d.runs.last().unwrap();
    assert_eq!(last.bytes, 1);
    assert_eq!((last.style.bg, last.style.underline_color), (Color::Rgb(1, 2, 3), Color::Palette(9)));
    // 10 entries: r e d ' ' 世 界 ' ' l n B, the two wide ones flagged.
    assert_eq!(d.wide, [false, false, false, false, true, true, false, false, false, false]);
}

#[test]
fn blanks_that_carry_a_background_stay_as_styled_spaces() {
    let line = encode(&rows_of(10, "\x1b[44mbar\x1b[K\x1b[0m", 0, 1));
    assert_eq!((text(&line), line.display_cols), ("bar       ", 10));
    let d = decode(&line.style, text(&line), false).unwrap();
    assert_eq!(d.runs, [Run { bytes: 10, style: Style { bg: Color::Palette(4), ..Style::default() }, link: None }]);
}

#[test]
fn wrapped_rows_join_into_one_logical_line() {
    let rows = rows_of(10, "0123456789abcdefghij12345", 0, 3);
    let line = encode(&rows);
    assert_eq!((text(&line), line.display_cols), ("0123456789abcdefghij12345", 25));
}

#[test]
fn a_malformed_style_blob_is_refused() {
    assert!(decode(&[9, 9, 9], "abc", false).is_none());
    assert!(decode(&[1], "abc", false).is_none());
}

#[test]
fn the_width_bitmap_is_found_without_decoding_the_blob() {
    // Styles, a link and several runs come before the bitmap, so the skip has to know every section's layout.
    let line = encode(&rows_of(
        40,
        "\x1b[31mred\x1b[0m 世界 \x1b]8;;http://x.test/\x07ln\x1b]8;;\x07\x1b[1;4:3;58;5;9;48;2;1;2;3mB\x1b[0m",
        0,
        1,
    ));
    let d = decode(&line.style, text(&line), true).unwrap();
    let (entries, bits) = wide_entries(&line.style).unwrap();
    assert_eq!(entries, d.wide.len());
    assert!((0..entries).all(|i| (bits[i / 8] >> (i % 8) & 1 == 1) == d.wide[i]));
    // Cut anywhere, or with something left over, it is refused.
    for cut in 0..line.style.len() {
        assert!(wide_entries(&line.style[..cut]).is_none(), "cut at {cut}");
    }
    assert!(wide_entries(&[line.style.clone(), vec![0]].concat()).is_none());
    assert!(wide_entries(&[]).is_none());
}
