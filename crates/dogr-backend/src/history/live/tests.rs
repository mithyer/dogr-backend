use super::*;

fn texts(lines: &[Stored]) -> Vec<(u64, &str)> {
    lines.iter().map(|l| (l.seq, l.text.as_str())).collect()
}

#[test]
fn wrapped_rows_are_one_line_and_the_blank_rows_of_the_screen_count() {
    let mut screen = Screen::new(5, 5, 1 << 20);
    screen.write(b"one\r\n0123456789\r\nz");
    // Rows: one / 01234+56789 (wrapped) / z / blank: five rows, four lines.
    let lines = live_lines(&screen, 0, 40);
    assert_eq!(texts(&lines), [(40, "one"), (41, "0123456789"), (42, "z"), (43, "")]);
    assert_eq!(lines[1].display_cols, 10);
}

#[test]
fn scrolled_rows_below_the_mark_come_first_and_rows_above_it_are_left_out() {
    let mut screen = Screen::new(4, 3, 1 << 20);
    screen.write(b"a\r\nb\r\nc\r\nd\r\ne");
    // `a` and `b` scrolled away; the screen is c / d / e.
    assert_eq!(screen.scrollback_rows(), 2);
    assert_eq!(texts(&live_lines(&screen, 1, 7)), [(7, "b"), (8, "c"), (9, "d"), (10, "e")]);
    assert_eq!(texts(&live_lines(&screen, screen.scrollback_rows(), 0)), [(0, "c"), (1, "d"), (2, "e")]);
}

#[test]
fn colors_are_kept_in_the_stored_form() {
    let mut screen = Screen::new(10, 2, 1 << 20);
    screen.write(b"\x1b[31mred\x1b[0m");
    let lines = live_lines(&screen, 0, 0);
    assert_eq!(lines[0].text, "red");
    assert!(!lines[0].style.is_empty());
}
