use super::*;

/// A fresh terminal of the same size with `payloads` written to it, as recovery does.
fn rebuilt(source: &Terminal, payloads: &[&[u8]]) -> Terminal {
    let (cols, rows) = source.size();
    let mut fresh = Terminal::new(cols, rows, 1 << 20);
    for payload in payloads {
        fresh.write(payload);
    }
    fresh
}

/// The soft-wrap flag of rows `from..from + count`, to compare line structure and not just text.
fn wraps(t: &Terminal, from: u32, count: u32) -> Vec<Option<bool>> {
    (from..from + count).map(|y| t.row_wraps(y)).collect()
}

#[test]
fn a_checkpoint_rebuilds_the_screen_its_modes_and_its_cursor() {
    let mut source = Terminal::new(30, 4, 1 << 20);
    for i in 0..8 {
        source.write(format!("\x1b[31mline {i}\x1b[0m\r\n").as_bytes());
    }
    source.write(b"\x1b]2;my title\x07\x1b[?2026h\x1b[?1004h\x1b[?7lprompt> ");
    let fresh = rebuilt(&source, &[&source.checkpoint_primary(0)]);
    assert_eq!(fresh.scrollback_rows(), 0, "no pending rows, no scrollback");
    assert_eq!(fresh.screen_rows(), source.screen_rows());
    assert_eq!(fresh.title(), "my title");
    assert!(fresh.dec_mode(1004));
    assert!(!fresh.dec_mode(2026), "synchronized output is never replayed");
    assert!(!fresh.dec_mode(7), "autowrap off survives");
    // Cursor, pen and every other mode: the same paint means the same state.
    assert_eq!(fresh.paint_with_reflow(0, true), source.paint_with_reflow(0, true));
}

#[test]
fn pending_rows_come_back_as_exactly_that_many_scrollback_rows() {
    // Complete lines waiting (the branch that must not add a blank row), and a long line still growing.
    for (name, text, first_pending_row) in [
        ("complete lines", "l0\r\nl1\r\nl2\r\nl3\r\nl4\r\nl5\r\nl6\r\nl7\r\nl8\r\n", 4),
        ("a growing line", "aa\r\nbb\r\ncc\r\nxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", 3),
    ] {
        let mut source = Terminal::new(10, 4, 1 << 20);
        source.write(text.as_bytes());
        let pending = source.scrollback_rows() - first_pending_row;
        assert!(pending >= 2, "{name}: the test needs several pending rows, has {pending}");
        let fresh = rebuilt(&source, &[&source.checkpoint_primary(pending)]);
        assert_eq!(fresh.scrollback_rows(), pending, "{name}");
        assert_eq!(fresh.plain_text_from(0), source.plain_text_from(first_pending_row), "{name}");
        let count = pending + 4;
        assert_eq!(wraps(&fresh, 0, count), wraps(&source, first_pending_row, count), "{name}: line structure");
    }
}

#[test]
fn more_pending_rows_than_the_scrollback_holds_are_cut_to_what_it_holds() {
    let mut source = Terminal::new(10, 4, 1 << 20);
    source.write(b"a\r\nb\r\nc\r\nd\r\ne\r\n");
    let held = source.scrollback_rows();
    let fresh = rebuilt(&source, &[&source.checkpoint_primary(1000)]);
    assert_eq!(fresh.scrollback_rows(), held);
}

#[test]
fn a_rebuilt_growing_line_still_reflows_on_a_resize() {
    let mut source = Terminal::new(10, 4, 1 << 20);
    source.write(b"top\r\n");
    source.write(&[b'x'; 45]);
    let pending = source.scrollback_rows() - 1;
    let mut fresh = rebuilt(&source, &[&source.checkpoint_primary(pending)]);
    source.resize(20, 4);
    fresh.resize(20, 4);
    // The row above the pending rows is not rebuilt, so only the growing line is compared. Typing on shows the
    // cursor came back at the same column of the same joined line.
    for t in [&mut source, &mut fresh] {
        t.write(b"Z");
    }
    assert_eq!(fresh.plain_text_from(0), source.plain_text_from(1));
}

#[test]
fn a_checkpoint_on_the_alternate_screen_rebuilds_both_screens_without_a_snapshot() {
    let mut source = Terminal::new(20, 4, 1 << 20);
    for i in 0..10 {
        source.write(format!("line {i}\r\n").as_bytes());
    }
    source.write(b"\x1b]2;shell\x07prompt$ ");
    let pending = 2;
    let before = source.checkpoint_primary(pending);
    source.write(b"\x1b[?1049h\x1b[2;3Hfull screen");
    assert!(source.alt_screen());

    let taken = snapshots_taken();
    let hidden = source.checkpoint_hidden_primary(pending).unwrap();
    assert_eq!(snapshots_taken(), taken + 1, "the hidden primary screen costs one, taken once and kept");
    assert_eq!(hidden, before, "the same primary payload as before the program started");
    source.write(b"\x1b[?1000h");
    let taken = snapshots_taken();
    let alt = source.checkpoint_alt();
    assert_eq!(snapshots_taken(), taken, "the alternate part takes no snapshot");

    let mut fresh = rebuilt(&source, &[&hidden, &alt]);
    assert!(fresh.alt_screen());
    assert_eq!(fresh.screen_rows(), source.screen_rows());
    assert!(fresh.dec_mode(1000), "modes set on the alternate screen come back");
    // Leaving the program shows the same primary screen and the same pending rows.
    source.write(b"\x1b[?1049l");
    fresh.write(b"\x1b[?1049l");
    assert_eq!(fresh.screen_rows(), source.screen_rows());
    assert_eq!(fresh.scrollback_rows(), pending);
    assert_eq!(fresh.title(), "shell");
}

#[test]
fn a_checkpoint_costs_the_screen_not_the_scrollback() {
    let mut source = Terminal::new(40, 10, 64 << 20);
    for i in 0..50_000 {
        source.write(format!("a line of output number {i}\r\n").as_bytes());
    }
    assert!(source.scrollback_rows() > 40_000);
    let taken = snapshots_taken();
    let primary = source.checkpoint_primary(3);
    assert_eq!(snapshots_taken(), taken);
    source.write(b"\x1b[?1049h\x1b[2;3Hfull screen");
    let alt = source.checkpoint_alt();
    assert_eq!(snapshots_taken(), taken);
    assert!(primary.len() < 8 << 10, "primary payload is {} bytes", primary.len());
    assert!(alt.len() < 8 << 10, "alternate payload is {} bytes", alt.len());
}

#[test]
fn the_wrong_screen_gives_nothing() {
    let mut t = Terminal::new(20, 4, 1 << 20);
    assert!(t.checkpoint_alt().is_empty());
    t.write(b"\x1b[?1049h");
    assert!(t.checkpoint_primary(0).is_empty());
}

/// Audit #8: entering alt screen via mode 47 (no DECSC saved) must not lose the primary cursor when
/// `checkpoint_hidden_primary` switches back (`?1049l` executes DECRC and resets the cursor to row 0).
#[test]
fn hidden_primary_checkpoint_under_mode_47_preserves_primary_cursor() {
    let mut t = Terminal::new(40, 10, 64 * 1024);
    t.write(b"line1\r\nline2\r\nline3\r\nhello");
    let expected_row = t.cursor_screen_row();
    assert_eq!(expected_row, 3);
    t.write(b"\x1b[?47hALT_CONTENT");
    assert!(t.alt_screen());

    let primary_payload = t.checkpoint_hidden_primary(0).unwrap();
    let mut rebuilt = Terminal::new(40, 10, 64 * 1024);
    rebuilt.write(&primary_payload);
    assert_eq!(
        rebuilt.cursor_screen_row(),
        expected_row,
        "checkpoint_hidden_primary ran DECRC via ?1049l and reset primary cursor from row {expected_row} to {}",
        rebuilt.cursor_screen_row()
    );
}

/// With 1049 the cursor is saved on the way in and comes back on the way out, whatever the alternate screen did with
/// its own; with 47 and 1047 nothing is saved and the primary screen gets the cursor the alternate one ends with.
#[test]
fn the_cursor_a_hidden_primary_gets_back_is_the_one_the_way_in_left_for_it() {
    for (enter, back) in [("\x1b[?1049h", 3), ("\x1b[?1047h", 7), ("\x1b[?47h", 7)] {
        let mut t = Terminal::new(40, 10, 64 * 1024);
        t.write(b"line1\r\nline2\r\nline3\r\nhello");
        t.write(enter.as_bytes());
        t.write(b"\x1b[8;1Halt");
        assert_eq!((t.alt_screen(), t.cursor_screen_row()), (true, 7), "{enter:?}");
        let payload = t.checkpoint_hidden_primary(0).unwrap();
        let mut rebuilt = Terminal::new(40, 10, 64 * 1024);
        rebuilt.write(&payload);
        assert_eq!(rebuilt.cursor_screen_row(), back, "primary cursor row after entering with {enter:?}");
    }
}
