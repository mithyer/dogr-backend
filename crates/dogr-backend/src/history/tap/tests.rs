use super::*;
use crate::history::extract::Placement;
use crate::history::{Options, ckpt, flags};
use crate::relay::Relay;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A scratch directory under the tests' temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        Scratch(crate::test_tmp().join(format!("dgrn-tap-{}", crate::platform::random_hex())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// A tap on `screen` over the history in the scratch directory.
fn tap(dir: &Scratch, screen: &mut Screen, start: Start, gap: bool) -> Tap {
    let history = Arc::new(History::open(&dir.0, Options::default()).unwrap());
    Tap::new(history, screen, start, gap).unwrap()
}

fn texts(tap: &Tap) -> Vec<String> {
    let all = tap.history().read(0, usize::MAX).unwrap();
    all.into_iter().map(|l| l.text).collect()
}

#[test]
fn one_huge_write_loses_no_row_even_when_the_scrollback_is_small() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 4, 1 << 14);
    let mut tap = tap(&dir, &mut screen, Start::Top, false);
    let mut relay = Relay::default();
    let output: String = (0..20_000).map(|i| format!("line {i}\r\n")).collect();
    tap.feed(&mut relay, &mut screen, output.as_bytes());
    tap.finish(&mut screen);
    let got = texts(&tap);
    let expected: Vec<String> = (0..20_000).map(|i| format!("line {i}")).collect();
    assert_eq!(got.len(), expected.len());
    assert_eq!(got, expected);
    let stored = tap.history().read(0, usize::MAX).unwrap();
    assert!(stored.iter().all(|l| l.flags & flags::GAP_BEFORE == 0), "no gap");
}

#[test]
fn viewers_get_the_same_bytes_with_a_tap_as_without() {
    let dir = Scratch::new();
    let mut with = Screen::new(20, 4, 1 << 20);
    let mut tap = tap(&dir, &mut with, Start::Top, false);
    let (mut relay_with, mut relay_without) = (Relay::default(), Relay::default());
    let mut without = Screen::new(20, 4, 1 << 20);
    // Escape sequences split anywhere, a query the screen answers, switches to the alternate screen, and plain text.
    let input = "plain\r\n\x1b[31mred\x1b[0m\r\n\x1b[6n\x1b]0;title\x07tail\r\n\x1b[?1049halt\x1b[?1049l".repeat(200);
    let bytes = input.as_bytes();
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for part in bytes.chunks(333) {
        a.extend(tap.feed(&mut relay_with, &mut with, part));
        b.extend(relay_without.feed(&mut without, part));
    }
    assert_eq!(a, b);
    assert_eq!(with.plain_text(), without.plain_text());
}

#[test]
fn finishing_makes_the_screen_lines_readable_and_keeps_them_across_a_reopen() {
    let dir = Scratch::new();
    {
        let mut screen = Screen::new(20, 4, 1 << 20);
        let mut tap = tap(&dir, &mut screen, Start::Top, false);
        let mut relay = Relay::default();
        tap.feed(&mut relay, &mut screen, b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
        tap.finish(&mut screen);
        assert_eq!(texts(&tap), ["one", "two", "three", "four", "five"]);
        assert!(tap.history().wait(std::time::Duration::from_secs(5)));
    }
    let mut screen = Screen::new(20, 4, 1 << 20);
    let tap = tap(&dir, &mut screen, Start::Top, true);
    assert_eq!(texts(&tap), ["one", "two", "three", "four", "five"]);
    assert_eq!(tap.history().next_seq(), 5);
}

#[test]
fn the_live_row_is_where_the_unexported_text_starts() {
    let dir = Scratch::new();
    let mut screen = Screen::new(10, 3, 1 << 20);
    let mut tap = tap(&dir, &mut screen, Start::Top, false);
    let mut relay = Relay::default();
    tap.feed(&mut relay, &mut screen, b"a\r\nb\r\nc\r\nd\r\ne");
    // `a` and `b` are in scrollback and exported; `c`, `d` and `e` are on the screen.
    assert_eq!(texts(&tap), ["a", "b"]);
    let row = tap.live_row(&screen).unwrap();
    assert_eq!(screen.plain_text_from(row), "c\nd\ne");
    assert_eq!(tap.history().next_seq(), 2);
}

#[test]
fn origin_exports_the_scrollback_a_screen_already_holds_and_top_does_not() {
    for (start, expected) in [(Start::Origin, vec!["a", "b", "c", "d"]), (Start::Top, vec!["c", "d"])] {
        let dir = Scratch::new();
        let mut screen = Screen::new(10, 2, 1 << 20);
        screen.write(b"a\r\nb\r\nc\r\nd");
        let mut tap = tap(&dir, &mut screen, start, false);
        tap.finish(&mut screen);
        assert_eq!(texts(&tap), expected, "{start:?}");
    }
}

#[test]
fn a_cut_hides_older_lines_from_reads() {
    let dir = Scratch::new();
    let history = Arc::new(History::open(&dir.0, Options::default()).unwrap());
    let mut old = Screen::new(10, 4, 1 << 20);
    old.write(b"old\r\n");
    let mut first = Tap::new(history.clone(), &mut old, Start::Origin, false).unwrap();
    first.finish(&mut old);
    // A new program on a new screen, the old screen discarded.
    let mut new = Screen::new(10, 4, 1 << 20);
    let mut second = Tap::new(history.clone(), &mut new, Start::Top, true).unwrap();
    second.cut();
    new.write(b"new\r\n");
    second.finish(&mut new);
    let all = history.read(0, usize::MAX).unwrap();
    let marked: Vec<(&str, bool)> =
        all.iter().map(|l| (l.text.as_str(), l.flags & flags::CLEAR_BOUNDARY != 0)).collect();
    assert_eq!(marked, [("old", false), ("new", true)]);
}

// Checkpoints: what a later run could rebuild from the file.

/// What two screens must share for one to stand in for the other. A rebuilt screen holds only the scrollback that
/// is not exported yet, so the text counts from the first unexported row and the cursor from the active screen.
#[derive(Debug, PartialEq)]
struct State {
    rows: Vec<String>,
    cursor_row: u32,
    alt: bool,
    title: String,
    /// The unexported text; not read on the alternate screen, which hides the mark.
    text: Option<String>,
}

/// * `mark` - the screen row where the unexported text begins (`None` on the alternate screen).
fn state(screen: &Screen, mark: Option<u32>) -> State {
    State {
        rows: screen.screen_rows(),
        cursor_row: screen.cursor_screen_row() - screen.scrollback_rows(),
        alt: screen.alt_screen(),
        title: screen.title(),
        text: mark.map(|row| screen.plain_text_from(row)),
    }
}

/// Wait for the checkpoint file to hold the checkpoint whose replay starts at `offset`.
fn wait_for(dir: &Scratch, offset: u64) -> ckpt::Ckpt {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Some(c)) = ckpt::read(&dir.0)
            && c.holder_raw_offset == offset
        {
            return c;
        }
        assert!(Instant::now() < end, "no checkpoint at offset {offset}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// What a later run would do with a checkpoint: rebuild the screen, put the extractor back where it stood, and
/// replay the output that came after. Returns what the screen holds and the lines exported on the way.
fn recover(c: &ckpt::Ckpt, raw: &[u8]) -> (State, Vec<String>) {
    let mut screen = Screen::new(c.cols, c.rows, 1 << 20);
    let (primary, alt) = c.payload.split_at(c.primary_len as usize);
    screen.write(primary);
    // The mark goes in while the primary screen is showing; the alternate one has no scrollback.
    let place = Placement { pending_rows: c.pending_rows, ref_row: c.ref_row };
    let mut extractor = Extractor::placed(&mut screen, place).unwrap();
    screen.write(alt);
    assert_eq!(screen.alt_screen(), c.alt_screen && c.alt_painted);
    let (mut relay, mut lines) = (Relay::default(), Vec::new());
    let mut emit = |l: crate::history::Line| lines.push(String::from_utf8(l.text).unwrap());
    for slice in raw[c.holder_raw_offset as usize..].chunks(SLICE) {
        // Cut where `Tap::feed` cuts: rows that scroll before a switch to the alternate screen are exported
        // from the primary screen, so they are not lost when the switch is in the same slice.
        let mut rest = slice;
        while let Some(at) = alt_switch_at(rest) {
            let (head, tail) = rest.split_at(at + 1);
            relay.feed(&mut screen, head);
            extractor.run(&mut screen, head, &mut emit);
            rest = tail;
        }
        relay.feed(&mut screen, rest);
        extractor.run(&mut screen, rest, &mut emit);
    }
    let mark = (!screen.alt_screen()).then(|| extractor.row(&screen).unwrap());
    (state(&screen, mark), lines)
}

/// Output with scrolling text, a line that wraps and grows, colors, a title, and three kinds of alternate-screen
/// session: one that starts right after scrolling output in the same slice, one that ends in the middle of
/// a slice, and one that leaves with RIS.
fn session() -> Vec<u8> {
    let mut s = String::new();
    for i in 0..25 {
        s += &format!("line {i}\r\n");
    }
    s += "a long line that wraps around this narrow screen more than once and is still growing";
    s += " until it ends\r\n\x1b]2;a title\x07\x1b[31mred\x1b[0m text\r\n";
    for i in 0..7 {
        s += &format!("scroll {i}\r\n");
    }
    s += "\x1b[?1049h\x1b[2J\x1b[H";
    for i in 0..6 {
        s += &format!("\x1b[{};1Hfull screen row {i}", i + 1);
    }
    s += "\x1b[?1049l";
    for i in 0..9 {
        s += &format!("after {i}\r\n");
    }
    // These two clear the alternate screen when they start, as programs do: what a finished session leaves on it
    // is not part of a checkpoint (a program that enters with mode 47 or 1047 and counts on it sees blanks).
    s += "\x1b[?25;1047h\x1b[2J\x1b[Hsecond session\x1b[?1047l\x1b[?47h\x1b[2J\x1b[Hthird";
    s += "\x1b[?47lback\r\n";
    for i in 0..9 {
        s += &format!("end {i}\r\n");
    }
    s += "\x1b[?1049h\x1b[HLAST\x1bc";
    s += "after reset\r\nfinal";
    s.into_bytes()
}

/// A checkpoint at every few chunks of output; each one, with the output after it, must give the screen and the
/// lines the live run has at every later checkpoint.
#[test]
fn a_checkpoint_and_the_output_after_it_rebuild_what_the_live_run_has() {
    let raw = session();
    // How many checkpoints were taken on the alternate screen, over all chunk sizes.
    let mut in_alt = 0;
    for chunk in [7, 37, 100, 512, 1000] {
        let dir = Scratch::new();
        let mut screen = Screen::new(20, 5, 1 << 20);
        let mut tap = tap(&dir, &mut screen, Start::Origin, false);
        let mut relay = Relay::default();
        let mut taken = Vec::new();
        let mut fed = 0;
        for (n, part) in raw.chunks(chunk).enumerate() {
            tap.feed(&mut relay, &mut screen, part);
            fed += part.len();
            if n % 3 != 0 && fed < raw.len() {
                continue;
            }
            tap.quiet(relay.held_len(), &screen);
            let offset = (fed - relay.held_len()) as u64;
            let c = wait_for(&dir, offset);
            let live: Vec<String> = texts(&tap);
            let mark = tap.live_row(&screen).filter(|_| !screen.alt_screen());
            taken.push((c, state(&screen, mark), live));
            // Every checkpoint so far, replayed to here, is this screen and these lines.
            let (_, want, live) = taken.last().unwrap();
            for (c, _, _) in &taken {
                let (got, lines) = recover(c, &raw[..fed]);
                let from = c.holder_raw_offset;
                assert_eq!(&got, want, "chunk {chunk}, from offset {from}, to {fed}");
                assert_eq!(lines, live[c.committed_next_seq as usize..], "chunk {chunk}, from offset {from}");
            }
        }
        in_alt += taken.iter().filter(|(c, _, _)| c.alt_screen).count();
    }
    assert!(in_alt > 10, "too few checkpoints on the alternate screen: {in_alt}");
}

// Checkpoint cadence, cost and the cases that take none.

#[test]
fn only_a_complete_switch_to_the_alternate_screen_is_found() {
    for (bytes, at) in [
        (&b"text\x1b[?1049hmore"[..], Some(4)),
        (b"\x1b[?25;1049h", Some(0)),
        (b"\x1b[?47h", Some(0)),
        (b"x\x1b[1mbold\x1b[?1047h", Some(9)),
        (b"\x1b[?1049l", None),
        (b"\x1b[?10490h", None),
        (b"\x1b[?1049", None),
        (b"\x1b[1049h", None),
        (b"\x1b[?25h\x1b[?2004h", None),
    ] {
        assert_eq!(alt_switch_at(bytes), at, "{:?}", String::from_utf8_lossy(bytes));
    }
}

/// Feed `count` lines through the tap in blocks of 4 KiB; returns the bytes fed.
fn feed_lines(tap: &mut Tap, relay: &mut Relay, screen: &mut Screen, count: usize) -> usize {
    let text: String = (0..count).map(|i| format!("line {i:>6}\r\n")).collect();
    for block in text.as_bytes().chunks(4096) {
        tap.feed(relay, screen, block);
    }
    text.len()
}

#[test]
fn a_cadence_checkpoint_comes_every_256_kib_and_costs_no_snapshot() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 5, 1 << 22);
    let mut tap = tap(&dir, &mut screen, Start::Origin, false);
    let mut relay = Relay::default();
    let taken = ghostty_vt::snapshots_taken();
    // Exactly 4 KiB of lines per block. The writer keeps only the newest checkpoint, so wait for each in turn.
    let block = "0123456789abcd\r\n".repeat(256);
    for round in 1..=2 {
        for _ in 0..CADENCE_BYTES / 4096 {
            tap.feed(&mut relay, &mut screen, block.as_bytes());
        }
        let c = wait_for(&dir, round * CADENCE_BYTES);
        assert!(!c.alt_screen && c.committed_next_seq > 0);
    }
    assert_eq!(ghostty_vt::snapshots_taken(), taken, "a checkpoint of the primary screen takes no snapshot");
}

/// Wait for a checkpoint taken on the alternate screen to be the one in the file.
fn wait_for_alt(dir: &Scratch) -> ckpt::Ckpt {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Some(c)) = ckpt::read(&dir.0)
            && c.alt_screen
        {
            return c;
        }
        assert!(Instant::now() < end, "no checkpoint on the alternate screen");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_alternate_screen_session_costs_one_snapshot_however_long_it_runs() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 5, 1 << 22);
    let mut tap = tap(&dir, &mut screen, Start::Origin, false);
    let mut relay = Relay::default();
    feed_lines(&mut tap, &mut relay, &mut screen, 30);
    tap.feed(&mut relay, &mut screen, b"\x1b[?1049h\x1b[2J");
    let (taken, before) = (ghostty_vt::snapshots_taken(), tap.raw_offset);
    // 600 KiB of full-screen painting: two cadence checkpoints, one snapshot of the primary screen behind it.
    let paint = "\x1b[1;1Hpainting the screen, row by row, again and again ".repeat(11_000);
    for block in paint.as_bytes().chunks(4096) {
        tap.feed(&mut relay, &mut screen, block);
    }
    assert!(tap.raw_offset - before > 2 * CADENCE_BYTES);
    assert_eq!(ghostty_vt::snapshots_taken(), taken + 1);
    let c = wait_for_alt(&dir);
    assert!(c.alt_painted && c.holder_raw_offset >= before + CADENCE_BYTES);
}

#[test]
fn a_resize_inside_the_alternate_screen_keeps_the_old_size_primary_payload() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 5, 1 << 20);
    let mut tap = tap(&dir, &mut screen, Start::Origin, false);
    let mut relay = Relay::default();
    feed_lines(&mut tap, &mut relay, &mut screen, 12);
    tap.feed(&mut relay, &mut screen, b"\x1b[?1049h\x1b[2J\x1b[Hfull screen");
    tap.quiet(relay.held_len(), &screen);
    let first = wait_for_alt(&dir);
    tap.resize(relay.held_len(), &mut screen, 30, 8);
    // A resize on the alternate screen takes no checkpoint: the file stays what it was.
    std::thread::sleep(ckpt::RESIZE_DELAY * 3);
    assert_eq!(ckpt::read(&dir.0).unwrap().unwrap(), first);
    // The next one still rebuilds the primary screen at the size it had, and says the alternate one is not in it.
    tap.feed(&mut relay, &mut screen, b" and more");
    tap.quiet(relay.held_len(), &screen);
    let end = Instant::now() + Duration::from_secs(5);
    let second = loop {
        let c = ckpt::read(&dir.0).unwrap().unwrap();
        if c.holder_raw_offset > first.holder_raw_offset {
            break c;
        }
        assert!(Instant::now() < end, "no second checkpoint");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert_eq!((second.cols, second.rows, second.alt_screen, second.alt_painted), (20, 5, true, false));
    // On the primary screen the resize does take one.
    tap.feed(&mut relay, &mut screen, b"\x1b[?1049l");
    tap.resize(relay.held_len(), &mut screen, 25, 6);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let c = ckpt::read(&dir.0).unwrap().unwrap();
        if (c.cols, c.rows) == (25, 6) {
            assert!(!c.alt_screen);
            break;
        }
        assert!(Instant::now() < end, "no checkpoint after the resize");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn output_that_entered_the_alternate_screen_unsliced_gets_no_checkpoint_until_it_leaves() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 5, 1 << 20);
    let mut tap = tap(&dir, &mut screen, Start::Origin, false);
    // Written by a path that does not cut at the switch (`run`, as the adopt replay does): rows scrolled before
    // the switch are not where the screen says, so a checkpoint of it could not place the mark.
    let bytes = b"a\r\nb\r\nc\r\nd\r\ne\r\nf\r\ng\r\n\x1b[?1049hfull";
    screen.write(bytes);
    tap.run(&mut screen, bytes);
    tap.output_done(0, &screen, bytes.len());
    tap.quiet(0, &screen);
    assert!(tap.since > 0, "no checkpoint was taken");
    let more = b"\x1b[?1049lback\r\n";
    screen.write(more);
    tap.run(&mut screen, more);
    tap.output_done(0, &screen, more.len());
    tap.quiet(0, &screen);
    assert_eq!(tap.since, 0);
    assert!(!wait_for(&dir, (bytes.len() + more.len()) as u64).alt_screen);
}

#[test]
fn a_quiet_terminal_gets_a_checkpoint_only_when_output_came_since_the_last() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 5, 1 << 20);
    let mut tap = tap(&dir, &mut screen, Start::Origin, false);
    let mut relay = Relay::default();
    tap.quiet(0, &screen);
    assert_eq!(tap.since, 0);
    let fed = feed_lines(&mut tap, &mut relay, &mut screen, 10);
    tap.quiet(relay.held_len(), &screen);
    assert_eq!(tap.since, 0);
    let c = wait_for(&dir, fed as u64);
    // A second sweep finds nothing new: it takes no checkpoint, so the file is not written again.
    ckpt::remove(&dir.0);
    tap.quiet(relay.held_len(), &screen);
    std::thread::sleep(Duration::from_millis(50));
    assert!(ckpt::read(&dir.0).unwrap().is_none());
    assert_eq!(c.committed_next_seq, 6, "lines scrolled out of the 5-row screen so far");
}

#[test]
fn the_epoch_checkpoint_is_the_empty_screen_and_comes_before_the_first_line() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 5, 1 << 20);
    let mut tap = tap(&dir, &mut screen, Start::Origin, false);
    tap.epoch(&screen);
    let c = wait_for(&dir, 0);
    assert_eq!((c.cols, c.rows, c.committed_next_seq, c.alt_screen), (20, 5, 0, false));
    let mut relay = Relay::default();
    feed_lines(&mut tap, &mut relay, &mut screen, 10);
    tap.finish(&mut screen);
    assert!(texts(&tap).len() >= 10);
}

#[test]
fn finishing_removes_the_checkpoint() {
    let dir = Scratch::new();
    let mut screen = Screen::new(20, 5, 1 << 20);
    let mut tap = tap(&dir, &mut screen, Start::Origin, false);
    let mut relay = Relay::default();
    let fed = feed_lines(&mut tap, &mut relay, &mut screen, 10);
    tap.quiet(relay.held_len(), &screen);
    wait_for(&dir, fed as u64);
    tap.finish(&mut screen);
    // The writer removes the file on its next pass.
    let end = Instant::now() + Duration::from_secs(5);
    while ckpt::read(&dir.0).unwrap().is_some() {
        assert!(Instant::now() < end, "the checkpoint stayed");
        std::thread::sleep(Duration::from_millis(2));
    }
}
