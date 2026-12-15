use super::*;
use crate::history::{Stored, flags, line, reflow::reflow};
use ghostty_vt::Terminal;

/// The stored form of `text` (one logical line), made the way the extractor makes it: painted into a terminal wide
/// enough to hold it in one row and encoded.
fn stored(seq: u64, text: &str) -> Stored {
    let mut screen = Terminal::new(500, 4, 1 << 20);
    screen.write(text.as_bytes());
    let l = line::encode(&[screen.read_row(0).unwrap()]);
    Stored {
        seq,
        flags: l.flags,
        display_cols: l.display_cols,
        text: String::from_utf8(l.text).unwrap(),
        style: l.style,
    }
}

/// `height` of a stored line, reading its bitmap the way the index will.
fn rows_of(line: &Stored, cols: u16) -> u32 {
    let wide = (line.flags & flags::HAS_WIDE != 0).then(|| line::wide_entries(&line.style).unwrap());
    height(line.display_cols, wide, cols)
}

/// How many rows the scratch terminal lays the line out in.
fn laid_out(line: &Stored, cols: u16) -> u32 {
    reflow(std::slice::from_ref(line), cols).len() as u32
}

/// Texts that stress the rule at every width: plain, empty, wide only, wide mixed with narrow at both parities,
/// emoji, combining marks, text-or-emoji presentation, keycaps, Hangul and styled runs.
const CORPUS: &[&str] = &[
    "",
    "a",
    "abcdefghijklmnopqrstuvwxyz0123456789",
    "你",
    "你好啊世界你好啊世界",
    "a你b好c啊d世e界f",
    "ab你好cd啊世ef界",
    "你a好b啊c世d界e",
    "😀😀😀😀😀😀",
    "x😀y😀z",
    "e\u{301}e\u{301}e\u{301} café 你\u{301}好",
    "\x1b[1;31m你好\x1b[0m plain \x1b[4mword\x1b[0m 世界",
    "ｆｕｌｌｗｉｄｔｈ ｔｅｘｔ ｗｉｔｈ ｎａｒｒｏｗ",
    "日本語のテキストと English mixed 한국어 text 中文",
    "1️⃣2️⃣3️⃣ keycaps #️⃣",
    "❤️ ✔️ ☺️ text-vs-emoji ⌚ ☎",
    "한글 ᄒ\u{1161}\u{11ab} jamo",
];

/// Characters made of several code points that a terminal joins into one cell: a family and a job (zero-width
/// joiners), flags, skin tones and a Devanagari conjunct.
const JOINED: &[&str] = &["👨‍👩‍👧‍👦 family 👨‍👩‍👧‍👦", "🇯🇵🇺🇸 flags 🇩🇪", "👍🏽👍🏿 skin 👋🏻", "🧑‍💻🧑‍🚀 job 🏳️‍🌈", "क्षि हिन्दी निर्णय"];

/// The widths the count is checked at: every one up to a wide window, and two common terminal widths.
fn widths() -> impl Iterator<Item = u16> {
    (2..=45).chain([80, 120])
}

#[test]
fn the_count_matches_what_the_scratch_terminal_lays_out_at_every_width() {
    for (n, text) in CORPUS.iter().chain(JOINED).enumerate() {
        let line = stored(n as u64, text);
        for cols in widths() {
            assert_eq!(rows_of(&line, cols), laid_out(&line, cols), "{text:?} at {cols} columns");
        }
    }
}

#[test]
fn at_one_column_every_entry_is_a_row_of_its_own() {
    for (n, text) in CORPUS.iter().enumerate() {
        let line = stored(n as u64, text);
        assert_eq!(rows_of(&line, 1), laid_out(&line, 1), "{text:?} at 1 column");
    }
}

#[test]
fn at_one_column_a_terminal_splits_joined_characters_which_the_count_cannot_see() {
    // A joined character needs two columns, so a one-column terminal keeps its code points in cells of their own. The
    // index has one entry for it and no text, so `terminal.history.metrics` does not offer width 1. If this fails,
    // libghostty no longer splits them and the limit can go.
    for (n, text) in JOINED.iter().enumerate() {
        let line = stored(n as u64, text);
        assert!(laid_out(&line, 1) > rows_of(&line, 1), "{text:?}");
    }
}

#[test]
fn a_line_that_fits_is_one_row_and_a_blank_line_is_one_row_at_any_width() {
    assert_eq!(height(0, None, 1), 1);
    assert_eq!(height(10, None, 10), 1);
    assert_eq!(height(11, None, 10), 2);
    assert_eq!(height(20, None, 10), 2, "a line that fills the last column does not wrap until text follows");
    assert_eq!(height(21, None, 10), 3);
    assert_eq!(height(5, None, 0), 5, "a width of 0 counts as 1");
}

#[test]
fn a_wide_character_that_does_not_fit_leaves_its_row_a_column_short() {
    // 你好啊世界: five wide entries, ten columns. At 5 columns two fit a row (4 columns), so three rows, not two.
    let bits = [0b0001_1111u8];
    assert_eq!(height(10, Some((5, &bits)), 5), 3);
    assert_eq!(height(10, Some((5, &bits)), 10), 1);
}
