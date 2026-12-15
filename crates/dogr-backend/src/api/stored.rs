//! `terminal.read` with `lines`: the live text of a terminal, and the stored lines before it when the screen's own
//! memory is shorter than what was asked for (`docs/dogr-backend/storage.md` 3.1, item 4).

use crate::history::{History, Stored, flags};
use crate::runtime::{Core, State};
use std::sync::Arc;

/// The stored lines before the live text of a terminal, as they were when the read started.
pub(super) struct Before {
    history: Arc<History>,
    /// The seq of the first live line: stored lines are `[first, end)`.
    end: u64,
    first: u64,
}

impl Before {
    /// How many stored lines there are.
    pub(super) fn len(&self) -> usize {
        (self.end - self.first.min(self.end)) as usize
    }

    /// Read the last `count` stored lines, off the async runtime.
    ///
    /// * `count` - at most this many (fewer when the history holds fewer).
    ///
    /// Returns the lines in order, or `None` when the disk could not be read.
    pub(super) async fn last(self, count: usize) -> Option<Vec<Stored>> {
        let from = self.end - count.min(self.len()) as u64;
        let (history, end) = (self.history, self.end);
        let read = tokio::task::spawn_blocking(move || history.read(from, (end - from) as usize)).await;
        read.ok()?.ok()
    }
}

/// The live text of terminal `id` and what is stored before it.
///
/// * `core` - the core, for the screen text of terminals that have no history.
/// * `st` - the core state.
/// * `id` - the terminal.
/// * `lines` - how many lines above the screen the caller wants; `0` wants the screen alone, which history cannot add to.
///
/// Returns the text (`None` when the terminal has no screen text at all) and, for a live terminal whose history holds
/// all it has scrolled away, the stored lines before the text.
pub(super) fn view(core: &Core, st: &State, id: u32, lines: usize) -> (Option<String>, Option<Before>) {
    if lines > 0
        && let (Some(tap), Some(screen)) = (st.taps.get(&id), st.screens.get(&id))
        && !screen.alt_screen()
        // A mark below the top of the screen is the old screen of a restored terminal: it stays on the screen
        // but is not stored, so the whole screen text is the better answer.
        && let Some(row) = tap.live_row(screen).filter(|row| *row <= screen.scrollback_rows())
    {
        let history = tap.history().clone();
        let (first, end) = (history.visible_from(), history.next_seq());
        return (Some(screen.plain_text_from(row)), Some(Before { history, end, first }));
    }
    (core.screen_text(st, id), None)
}

/// Put the stored lines in front of the live text.
///
/// * `stored` - the lines read, oldest first.
/// * `live` - the live text.
///
/// Returns the joined text, and whether it is whole: a gap in the stored lines makes it not.
pub(super) fn join(stored: &[Stored], live: String) -> (String, bool) {
    let whole = stored.iter().skip(1).all(|l| l.flags & flags::GAP_BEFORE == 0);
    let mut text: Vec<&str> = stored.iter().map(|l| l.text.as_str()).collect();
    if !live.is_empty() {
        text.push(&live);
    }
    (text.join("\n"), whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(seq: u64, text: &str, flags: u16) -> Stored {
        Stored { seq, flags, display_cols: 80, text: text.into(), style: Vec::new() }
    }

    #[test]
    fn the_stored_lines_come_before_the_live_text_and_a_gap_inside_them_says_incomplete() {
        let lines = [stored(0, "a", flags::GAP_BEFORE), stored(1, "b", 0)];
        assert_eq!(
            join(&lines, "live".into()),
            ("a\nb\nlive".into(), true),
            "a gap before the first line is not inside"
        );
        let lines = [stored(0, "a", 0), stored(1, "b", flags::GAP_BEFORE)];
        assert_eq!(join(&lines, String::new()), ("a\nb".into(), false), "lines are missing between a and b");
    }
}
