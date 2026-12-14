//! One terminal's history, fed from its output.
//!
//! A [`Tap`] owns the terminal's [`History`] and its [`Extractor`]. Output goes in through [`Tap::feed`], which cuts it
//! into small slices and exports after each one, so no burst scrolls rows out of the in-memory scrollback unseen.

use super::{Extractor, History};
use crate::relay::Relay;
use ghostty_vt::Terminal as Screen;
use std::io;
use std::sync::Arc;

/// Output is given to the screen in slices of at most this many bytes, with an export after each. A slice can push
/// at most this many rows out of scrollback, far fewer than any scrollback holds.
const SLICE: usize = 512;

/// Where a tap starts on its screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// The oldest row the screen holds: everything in it is exported (a new terminal, or a screen restored where no
    /// history exists yet).
    Origin,
    /// The top of the active screen: whatever is in scrollback is not exported (a screen rebuilt by replay, whose
    /// scrollback may already be stored).
    Top,
    /// A screen restored from a snapshot of one this history already ran on: continue exactly where it stopped.
    Resume,
    /// The cursor row: what is painted above it (a restored old screen and its banner) is display only.
    Cursor,
}

/// The history of one terminal and the extractor that fills it.
// TEST: history/tap/tests.rs
pub struct Tap {
    extractor: Extractor,
    history: Arc<History>,
}

impl Tap {
    /// Start extracting from `screen` into `history`.
    ///
    /// * `history` - the terminal's history, opened by the caller (it outlives the screen).
    /// * `screen` - the terminal's screen, on its primary buffer.
    /// * `start` - where on the screen extraction begins.
    /// * `gap` - lines may be missing right before the next one (a screen rebuilt from replay or a new process).
    ///
    /// Returns an error when the screen cannot track a row.
    pub fn new(history: Arc<History>, screen: &mut Screen, start: Start, gap: bool) -> io::Result<Tap> {
        let extractor = match start {
            Start::Origin => Extractor::origin(screen),
            Start::Top => Extractor::new(screen),
            Start::Resume => Extractor::resume(screen),
            Start::Cursor => Extractor::at_cursor(screen),
        }
        .ok_or_else(|| io::Error::other("the screen cannot track a row"))?;
        let mut tap = Tap { extractor, history };
        if gap {
            tap.extractor.mark_gap();
        }
        Ok(tap)
    }

    /// Cut the history here: reads show nothing from before the next line, though it stays stored.
    // TEST: history/tap/tests.rs[a_cut_hides_older_lines_from_reads]
    pub fn cut(&mut self) {
        self.extractor.mark_cut();
        self.apply_cut();
    }

    /// Cut the history when the extractor saw a boundary (the terminal cleared its scrollback).
    fn apply_cut(&mut self) {
        if self.extractor.take_cut() {
            self.history.cut();
        }
    }

    /// The history this tap writes.
    pub fn history(&self) -> &Arc<History> {
        &self.history
    }

    /// The screen row where text that is not stored yet begins, or `None` when the mark was lost.
    pub fn live_row(&self, screen: &Screen) -> Option<u32> {
        self.extractor.row(screen)
    }

    /// Give program output to the relay and its screen in slices, exporting after each.
    ///
    /// * `relay` - the terminal's relay.
    /// * `screen` - the terminal's screen.
    /// * `bytes` - the program's output.
    ///
    /// Returns what the relay returns for the viewers: the same bytes `relay.feed(screen, bytes)` would.
    pub fn feed(&mut self, relay: &mut Relay, screen: &mut Screen, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        for slice in bytes.chunks(SLICE) {
            out.extend(relay.feed(screen, slice));
            self.run(screen, slice);
        }
        out
    }

    /// Export what the bytes just written to the screen pushed into scrollback.
    ///
    /// * `screen` - the screen the bytes were written to.
    /// * `written` - those bytes.
    pub fn run(&mut self, screen: &mut Screen, written: &[u8]) {
        let history = &self.history;
        self.extractor.run(screen, written, &mut |line| {
            history.push(line);
        });
        self.apply_cut();
    }

    /// The terminal ended: export the lines still on its screen and hand everything to the writer.
    ///
    /// * `screen` - the terminal's last screen.
    pub fn finish(&mut self, screen: &mut Screen) {
        let history = &self.history;
        self.extractor.finish(screen, &mut |line| {
            history.push(line);
        });
        self.history.flush(true);
    }
}

#[cfg(test)]
mod tests;
