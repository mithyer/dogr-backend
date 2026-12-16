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

/// The lines a terminal exports for `bytes` fed in `slice`-byte pieces, then finished.
fn exported(cols: u16, rows: u16, bytes: &[u8]) -> Vec<String> {
    let mut rig = Rig::new(cols, rows, 1 << 20);
    rig.feed(bytes, 16);
    rig.finish();
    rig.texts().iter().map(|t| t.to_string()).collect()
}

impl Rig {
    /// End the terminal: export what is still on the screen.
    fn finish(&mut self) {
        let lines = &mut self.lines;
        self.extractor.finish(&mut self.screen, &mut |l| lines.push(l));
    }
}

#[test]
fn finishing_exports_what_is_still_on_the_screen_once() {
    let mut rig = Rig::new(10, 4, 1 << 20);
    rig.feed(b"a\r\nb\r\nc", 512);
    assert!(rig.lines.is_empty());
    rig.finish();
    assert_eq!(rig.texts(), ["a", "b", "c"], "blank rows under the text are not lines");
    rig.finish();
    assert_eq!(rig.texts(), ["a", "b", "c"], "a second finish adds nothing");
}

#[test]
fn a_restored_snapshot_resumes_without_losing_or_repeating_a_line() {
    let mut output = Vec::new();
    for i in 0..30 {
        let long = if i % 7 == 3 { "w".repeat(25) } else { String::new() };
        output.extend(format!("n{i} {long}\r\n").bytes());
    }
    let whole = exported(10, 4, &output);
    assert!(whole.len() >= 30);
    for cut in (0..output.len()).step_by(5) {
        let mut before = Rig::new(10, 4, 1 << 20);
        before.feed(&output[..cut], 16);
        let snapshot = before.screen.snapshot().expect("snapshot");
        let mut screen = Terminal::restore(&snapshot, 1 << 20).expect("restore");
        let extractor = Extractor::resume(&mut screen).expect("resume");
        let mut after = Rig { screen, extractor, lines: Vec::new() };
        after.feed(&output[cut..], 16);
        after.finish();
        let mut joined: Vec<String> = before.texts().iter().map(|t| t.to_string()).collect();
        joined.extend(after.texts().iter().map(|t| t.to_string()));
        assert_eq!(joined, whole, "cut at byte {cut}");
    }
}

#[test]
fn a_mark_at_the_cursor_exports_nothing_that_was_already_painted() {
    let mut screen = Terminal::new(10, 4, 1 << 20);
    screen.write(b"old 1\r\nold 2\r\nold 3\r\nold 4\r\nold 5\r\n");
    let extractor = Extractor::at_cursor(&mut screen).expect("mark");
    let mut rig = Rig { screen, extractor, lines: Vec::new() };
    rig.feed(b"new 1\r\nnew 2\r\nnew 3\r\nnew 4\r\n", 8);
    rig.finish();
    assert_eq!(rig.texts(), ["new 1", "new 2", "new 3", "new 4"]);
}

#[test]
fn rows_painted_above_a_mark_at_the_cursor_are_seen_until_scrollback_loses_them() {
    // A screen that painted nothing, and an old screen still on the active screen.
    let mut empty = Terminal::new(10, 4, 1 << 20);
    let extractor = Extractor::at_cursor(&mut empty).expect("mark");
    assert!(!extractor.painted_above(&empty), "nothing above");
    let mut on_screen = Terminal::new(10, 4, 1 << 20);
    on_screen.write(b"old 1\r\nold 2\r\n");
    let extractor = Extractor::at_cursor(&mut on_screen).expect("mark");
    assert!(extractor.painted_above(&on_screen), "the old screen is above the mark");
    // Output scrolls the old screen and the mark into scrollback together: only the row above the mark still tells.
    on_screen.write(&b"new\r\n".repeat(6));
    assert!(extractor.row(&on_screen).unwrap() <= on_screen.scrollback_rows(), "the mark is in scrollback");
    assert!(extractor.painted_above(&on_screen), "the old screen went along (Audit #16)");
    // The old screen pushed into scrollback with the cursor sent home: the mark sits at the top of the active
    // screen as if nothing were above it.
    let mut pushed = Terminal::new(10, 4, 1 << 20);
    pushed.write(b"old 1\r\nold 2\r\n");
    pushed.write(&b"\n".repeat(4));
    pushed.write(b"\x1b[H");
    let extractor = Extractor::at_cursor(&mut pushed).expect("mark");
    assert_eq!(extractor.row(&pushed), Some(pushed.scrollback_rows()));
    assert!(extractor.painted_above(&pushed), "rows above the mark are still there");
    pushed.write(b"\x1b[3J");
    assert!(!extractor.painted_above(&pushed), "scrollback was cleared");
}

#[test]
fn a_line_read_with_clustering_off_says_so() {
    let mut rig = Rig::new(20, 3, 1 << 20);
    // ASCII reads the same either way; a joined emoji does not. Mode 2027 is on until the program turns it off.
    // A line is read when it scrolls off, so the first two leave the screen before the mode is switched off.
    rig.feed("plain\r\n\u{1f468}\u{200d}\u{1f469}\r\n\r\n\r\n\r\n".as_bytes(), 512);
    rig.feed("\x1b[?2027lplain\r\n\u{1f468}\u{200d}\u{1f469}\r\n\r\n\r\n\r\n".as_bytes(), 512);
    let said: Vec<(&str, u16)> = rig
        .lines
        .iter()
        .filter(|l| !l.text.is_empty())
        .map(|l| (if l.text.is_ascii() { "ascii" } else { "joined" }, l.flags & flags::NO_CLUSTER))
        .collect();
    assert_eq!(said, [("ascii", 0), ("joined", 0), ("ascii", 0), ("joined", flags::NO_CLUSTER)]);
}

/// A screen as a planned restart brings it back: the snapshot of `screen`, restored.
fn restored(screen: &Terminal) -> Terminal {
    Terminal::restore(&screen.snapshot().unwrap(), 1 << 20).unwrap()
}

#[test]
fn a_carried_mark_lands_where_it_was_on_the_restored_screen_also_behind_the_alternate_one() {
    // An old screen painted above the mark, then output that scrolls both into scrollback: the primary screen.
    let mut screen = Terminal::new(10, 4, 1 << 20);
    screen.write(b"old 1\r\nold 2\r\n");
    let mut extractor = Extractor::at_cursor(&mut screen).unwrap();
    let mut lines = Vec::new();
    screen.write(b"new 1\r\nnew 2\r\nnew 3\r\nnew 4\r\nnew 5\r\n");
    extractor.run(&mut screen, b"", &mut |l| lines.push(l));
    let (row, entry) = (extractor.row(&screen).unwrap(), extractor.placement(&screen));
    let carried = extractor.carried(&screen, None).unwrap();
    assert_eq!((carried.place, carried.painted, carried.alt), (entry, true, false));

    let mut after = restored(&screen);
    let continued = Extractor::continued(&mut after, carried).unwrap();
    assert_eq!(continued.row(&after), Some(row), "the mark is where it was");
    assert!(continued.painted_above(&after), "and the old screen is still told apart");

    // The program goes to the alternate screen: its rows hide the mark, so the place before the switch is given.
    screen.write(b"\x1b[?1049hALT");
    assert!(extractor.carried(&screen, None).is_none(), "without the place before the switch there is nothing to keep");
    let carried = extractor.carried(&screen, Some(entry)).unwrap();
    assert_eq!((carried.place, carried.painted, carried.alt), (entry, true, true));
    let mut behind = restored(&screen);
    assert!(behind.alt_screen());
    let mut waiting = Extractor::continued(&mut behind, carried).unwrap();
    assert_eq!(
        waiting.carried(&behind, Some(entry)).unwrap(),
        carried,
        "a second restart while waiting keeps the same"
    );
    let mut exported = Vec::new();
    waiting.run(&mut behind, b"", &mut |l| exported.push(l));
    assert!(exported.is_empty(), "nothing is exported while the program is on the alternate screen");
    behind.write(b"\x1b[?1049l");
    waiting.run(&mut behind, b"\x1b[?1049l", &mut |l| exported.push(l));
    assert_eq!(waiting.row(&behind), Some(row), "the mark is placed when the program leaves");
    assert!(waiting.painted_above(&behind));
    assert!(exported.is_empty(), "the rows behind the alternate screen are not exported again");

    // A resize while it waits reflows the screen behind: the place means nothing any more.
    let mut behind = restored(&screen);
    let mut waiting = Extractor::continued(&mut behind, carried).unwrap();
    waiting.lose_place();
    behind.write(b"\x1b[?1049l");
    waiting.run(&mut behind, b"", &mut |l| exported.push(l));
    assert_eq!(waiting.row(&behind), Some(behind.scrollback_rows()), "the top of the active screen");
    assert_eq!(waiting.pending & flags::GAP_BEFORE, flags::GAP_BEFORE, "and lines may be missing");
}

#[test]
fn a_noted_gap_flags_the_next_line_only() {
    let mut rig = Rig::new(10, 3, 1 << 20);
    rig.extractor.mark_gap();
    rig.feed(b"a\r\nb\r\nc\r\nd\r\ne\r\n", 512);
    assert_eq!(rig.marks(), [(0, flags::GAP_BEFORE)]);
}

#[test]
fn clearing_scrollback_asks_for_a_cut_even_when_nothing_was_lost_and_even_when_split() {
    let mut rig = Rig::new(20, 4, 1 << 20);
    let first: String = (0..10).map(|i| format!("old {i}\r\n")).collect();
    rig.feed(first.as_bytes(), 512);
    assert!(!rig.extractor.take_cut());
    rig.feed(b"\x1b[3J", 512);
    assert!(rig.extractor.take_cut(), "one cut");
    assert!(!rig.extractor.take_cut(), "asked once");
    for split in 1..4 {
        let seq = b"\x1b[3J";
        rig.feed(&seq[..split], 512);
        assert!(!rig.extractor.take_cut(), "half a sequence is not a clear");
        rig.feed(&seq[split..], 512);
        assert!(rig.extractor.take_cut(), "split after {split} bytes");
    }
    rig.feed(b"\x1b", 512);
    rig.feed(b"c", 512);
    assert!(rig.extractor.take_cut(), "RIS split in two");
}

#[test]
fn the_placement_of_the_mark_survives_a_rebuilt_screen() {
    let scrolled: String = (0..30).map(|i| format!("line {i}\r\n")).collect();
    let wrapping = format!("{scrolled}a line that is longer than twenty columns and still growing");
    for (name, before) in [("empty", ""), ("on screen", "a\r\nb\r\n"), ("scrolled", &scrolled), ("wrapping", &wrapping)]
    {
        let mut rig = Rig::new(20, 4, 1 << 20);
        rig.feed(before.as_bytes(), 7);
        // Take a checkpoint of the screen, rebuild a screen from it and put an extractor on it where the first
        // one stands.
        let place = rig.extractor.placement(&rig.screen);
        let mut rebuilt = Terminal::new(20, 4, 1 << 20);
        rebuilt.write(&rig.screen.checkpoint_primary(place.pending_rows));
        let mut extractor = Extractor::placed(&mut rebuilt, place).unwrap();
        // The same output afterwards exports the same lines from both.
        let exported = rig.lines.len();
        let more = " and then it ends\r\nnext\r\nnext line that wraps around the width of this screen\r\n".repeat(5);
        rig.feed(more.as_bytes(), 7);
        let mut got = Vec::new();
        for chunk in more.as_bytes().chunks(7) {
            rebuilt.write(chunk);
            extractor.run(&mut rebuilt, chunk, &mut |l| got.push(String::from_utf8(l.text).unwrap()));
        }
        assert_eq!(got, rig.texts()[exported..], "{name}");
    }
}

/// Audit #7: `CSI 3J` split across 3+ reads (`"\x1b["`, `"3"`, `"J"`) must still trigger `take_cut()` and
/// flag a lost pending mark with `CLEAR_BOUNDARY` instead of `GAP_BEFORE` (`Extractor::clears` checks `written`
/// instead of `joined` when updating `self.carry`).
#[test]
fn csi_3j_split_across_three_chunks_triggers_cut_and_clear_boundary() {
    let mut screen = Terminal::new(10, 4, 64 * 1024);
    let mut ex = Extractor::origin(&mut screen).unwrap();
    let mut out = Vec::new();
    // Create a wrapped line straddling scrollback so the tracked mark sits inside scrollback (`pending_rows > 0`).
    let long = b"0123456789abcdefghij0123456789abcdefghij0123456789";
    screen.write(long);
    ex.run(&mut screen, long, &mut |l| out.push(l));
    assert!(ex.placement(&screen).pending_rows > 0);
    assert!(!ex.take_cut());

    for chunk in [&b"\x1b["[..], &b"3"[..], &b"J"[..]] {
        screen.write(chunk);
        ex.run(&mut screen, chunk, &mut |l| out.push(l));
    }
    assert_eq!(screen.scrollback_rows(), 0, "terminal cleared its scrollback");
    assert!(ex.take_cut(), "CSI 3J split across 3 chunks must trigger take_cut()");

    let stored = out.len();
    let after = b"\r\na1\r\na2\r\na3\r\na4\r\na5\r\n";
    screen.write(after);
    ex.run(&mut screen, after, &mut |l| out.push(l));
    // The first line stored after the clear is the one that carries the boundary: here the rest of the long line,
    // whose first row went with the scrollback.
    let first_after = out.get(stored).expect("a line was stored after the clear");
    assert_ne!(first_after.flags & flags::CLEAR_BOUNDARY, 0, "got flags={:#x}", first_after.flags);
    assert_eq!(first_after.flags & flags::GAP_BEFORE, 0, "CSI 3J must not be mislabeled as GAP_BEFORE");
}

/// Audit #17: steady-state `CSI 3J` when the mark already sits on active row 0 still cleared scrollback, so the
/// next stored line must carry `flags::CLEAR_BOUNDARY` as documented on `history::flags::CLEAR_BOUNDARY`.
#[test]
fn csi_3j_with_mark_on_active_screen_sets_clear_boundary_on_next_line() {
    let mut screen = Terminal::new(40, 4, 64 * 1024);
    let mut ex = Extractor::origin(&mut screen).unwrap();
    let mut out = Vec::new();
    let before = b"b1\r\nb2\r\nb3\r\nb4\r\nb5\r\n";
    screen.write(before);
    ex.run(&mut screen, before, &mut |l| out.push(l));
    assert_eq!(ex.placement(&screen).pending_rows, 0);

    let clr = b"\x1b[H\x1b[2J\x1b[3J";
    screen.write(clr);
    ex.run(&mut screen, clr, &mut |l| out.push(l));
    assert!(ex.take_cut());

    let after = b"c1\r\nc2\r\nc3\r\nc4\r\nc5\r\n";
    screen.write(after);
    ex.run(&mut screen, after, &mut |l| out.push(l));
    let c1 = out.iter().find(|l| l.text == b"c1").unwrap();
    assert_ne!(c1.flags & flags::CLEAR_BOUNDARY, 0, "expected CLEAR_BOUNDARY after clear, got {:#x}", c1.flags);
}
