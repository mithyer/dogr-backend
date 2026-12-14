use super::*;
use ghostty_vt::Terminal;

/// A terminal with its extractor and the lines the extractor produced so far.
struct Rig {
    screen: Terminal,
    extractor: Extractor,
    lines: Vec<Line>,
}

impl Rig {
    fn new(cols: u16, rows: u16, scrollback: usize) -> Rig {
        let mut screen = Terminal::new(cols, rows, scrollback);
        let extractor = Extractor::new(&mut screen).unwrap();
        Rig { screen, extractor, lines: Vec::new() }
    }

    /// Feed `bytes` in slices of at most `slice` bytes, running the extractor after each.
    fn feed(&mut self, bytes: &[u8], slice: usize) {
        for chunk in bytes.chunks(slice) {
            self.screen.write(chunk);
            let lines = &mut self.lines;
            self.extractor.run(&mut self.screen, chunk, &mut |l| lines.push(l));
        }
    }

    /// The flags that say something happened (everything but "this line is empty"), with the line's index.
    fn marks(&self) -> Vec<(usize, u16)> {
        let marked = |(i, l): (usize, &Line)| (l.flags & !flags::EMPTY != 0).then_some((i, l.flags & !flags::EMPTY));
        self.lines.iter().enumerate().filter_map(marked).collect()
    }

    fn texts(&self) -> Vec<&str> {
        self.lines.iter().map(|l| std::str::from_utf8(&l.text).unwrap()).collect()
    }
}

#[test]
fn every_scrolled_off_line_is_exported_once_and_in_order() {
    let mut rig = Rig::new(20, 4, 1 << 20);
    let output: String = (0..100).map(|i| format!("line {i}\r\n")).collect();
    rig.feed(output.as_bytes(), 7);
    // 100 lines and the empty row under them; the last 4 rows are still on the screen.
    let expected: Vec<String> = (0..97).map(|i| format!("line {i}")).collect();
    assert_eq!(rig.texts(), expected);
    assert!(rig.marks().is_empty(), "{:?}", rig.marks());
}

#[test]
fn a_wrapped_line_is_committed_only_when_all_its_rows_are_in_scrollback() {
    let mut rig = Rig::new(10, 3, 1 << 20);
    rig.feed(b"0123456789abcdefghij12", 512);
    assert!(rig.lines.is_empty(), "all three rows are still on the screen");
    rig.feed(b"\r\nz1", 512);
    rig.feed(b"\r\nz2", 512);
    assert!(rig.lines.is_empty(), "two rows scrolled off, the third is the end of the line");
    rig.feed(b"\r\nz3", 512);
    assert_eq!(rig.texts(), ["0123456789abcdefghij12"]);
    rig.feed(b"\r\n\r\n\r\n", 512);
    assert_eq!(rig.texts()[..4], ["0123456789abcdefghij12", "z1", "z2", "z3"], "and never again");
}

#[test]
fn redraws_inside_the_screen_are_not_exported() {
    let mut rig = Rig::new(20, 4, 1 << 20);
    rig.feed(b"a\r\nb\r\nprogress 0", 512);
    for i in 1..=10 {
        rig.feed(format!("\r\x1b[2Kprogress {i}").as_bytes(), 512);
    }
    assert!(rig.lines.is_empty());
    rig.feed(b"\r\n\r\n\r\n\r\n", 512);
    assert_eq!(rig.texts(), ["a", "b", "progress 10"]);
}

#[test]
fn eight_kib_of_newlines_in_slices_leave_no_gap() {
    let mut rig = Rig::new(20, 4, 1 << 18);
    rig.feed(&[b'\n'; 8192], 512);
    assert_eq!(rig.lines.len(), 8192 + 1 - 4);
    assert!(rig.marks().is_empty() && rig.lines.iter().all(|l| l.text.is_empty()));
}

#[test]
fn a_burst_the_scrollback_cannot_hold_is_a_flagged_gap() {
    let mut rig = Rig::new(20, 4, 1 << 14);
    rig.feed(&[b'\n'; 8192], 8192);
    rig.feed(b"after\r\n\r\n\r\n\r\n\r\n", 512);
    assert!(rig.lines.len() < 8192, "rows were pruned before the extractor ran: {}", rig.lines.len());
    let marks = rig.marks();
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(marks[0].1, flags::GAP_BEFORE);
}

#[test]
fn a_reset_is_a_boundary_and_never_rewrites_what_was_exported() {
    let mut rig = Rig::new(20, 4, 1 << 20);
    let first: String = (0..10).map(|i| format!("old {i}\r\n")).collect();
    rig.feed(first.as_bytes(), 512);
    let exported = rig.texts().len();
    assert!(exported > 0 && rig.marks().is_empty());
    rig.feed(b"\x1bc", 512);
    rig.feed(b"new 0\r\nnew 1\r\nnew 2\r\nnew 3\r\nnew 4\r\nnew 5\r\n", 512);
    let texts = rig.texts();
    assert_eq!(texts[..exported], (0..exported).map(|i| format!("old {i}")).collect::<Vec<_>>()[..]);
    assert_eq!(rig.marks(), [(exported, flags::CLEAR_BOUNDARY)], "on the first line after the reset");
    assert_eq!(texts.iter().filter(|t| t.starts_with("new")).count(), 3, "{texts:?}");
}

#[test]
fn erasing_scrollback_loses_nothing_that_was_exported_and_flags_what_it_took() {
    let mut rig = Rig::new(20, 4, 1 << 20);
    let first: String = (0..10).map(|i| format!("old {i}\r\n")).collect();
    rig.feed(first.as_bytes(), 512);
    rig.feed(b"\x1b[3J", 512);
    assert!(rig.marks().is_empty(), "everything scrolled off was exported already: nothing was lost");
    // Lines and the erase in one write: the erase takes lines nobody exported.
    rig.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\n\x1b[3J", 4096);
    rig.feed(b"g\r\nh\r\ni\r\nj\r\nk\r\nl\r\n", 512);
    let marks = rig.marks();
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(marks[0].1, flags::CLEAR_BOUNDARY);
}

#[test]
fn the_alternate_screen_is_never_exported_and_its_exit_is_marked() {
    let mut rig = Rig::new(20, 4, 1 << 20);
    rig.feed(b"before 1\r\nbefore 2\r\nbefore 3\r\nbefore 4\r\n", 512);
    let before = rig.lines.len();
    rig.feed(b"\x1b[?1049h", 512);
    let alt: String = (0..60).map(|i| format!("alt {i}\r\n")).collect();
    rig.feed(alt.as_bytes(), 9);
    assert_eq!(rig.lines.len(), before, "nothing leaves the alternate screen");
    rig.feed(b"\x1b[?1049lback 1\r\nback 2\r\nback 3\r\nback 4\r\n", 512);
    assert!(rig.texts().iter().all(|t| !t.starts_with("alt")), "{:?}", rig.texts());
    let marked: Vec<_> = rig.lines.iter().filter(|l| l.flags & flags::ALT_EXIT != 0).collect();
    assert_eq!(marked.len(), 1);
    assert!(rig.lines[before..].iter().position(|l| l.flags & flags::ALT_EXIT != 0) == Some(0), "the next line after");
}

#[test]
fn a_resize_never_exports_a_line_twice() {
    let mut rig = Rig::new(40, 4, 1 << 20);
    let first: String = (0..12).map(|i| format!("{i:02} {}\r\n", "w".repeat(30))).collect();
    rig.feed(first.as_bytes(), 100);
    rig.screen.resize(12, 4);
    rig.feed(b"x\r\n", 512);
    let more: String = (12..20).map(|i| format!("{i:02} {}\r\n", "w".repeat(30))).collect();
    rig.feed(more.as_bytes(), 100);
    rig.feed(b"\r\n\r\n\r\n\r\n\r\n", 512);
    let marks: Vec<_> = rig.texts().into_iter().filter_map(|t| t.get(..2).map(str::to_string)).collect();
    let mut seen = marks.clone();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), marks.len(), "{marks:?}");
    assert!(rig.marks().is_empty(), "{:?}", rig.marks());
}
