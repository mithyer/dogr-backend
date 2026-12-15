//! Persistent history of a terminal's primary screen, one logical line per record.
//!
//! The extractor encodes every finished line and hands it to [`History::push`]. Lines wait in a bounded RAM buffer and a
//! writer thread moves them to disk in large batches (`buffer.rs`, the format in `store.rs`). Readers see disk and
//! buffer as one list, so a line is readable before it is on disk. The design is in `docs/dogr-backend/storage.md`.

mod buffer;
pub mod ckpt;
pub mod extract;
pub mod limits;
pub mod line;
pub mod live;
pub mod metrics;
pub mod pager;
pub mod recover;
pub mod reflow;
pub mod search;
pub(crate) mod store;
pub mod tap;

pub use buffer::{DiskView, History, Options};
pub use extract::{Carried, Extractor};
pub use store::Store;
pub use tap::{Start, Tap};

/// Bits of [`Line::flags`] and [`Stored::flags`] (the `.idx` record flags).
pub mod flags {
    /// The line holds a wide (2-cell) entry, so its `.style` carries a width bitmap.
    pub const HAS_WIDE: u16 = 1 << 0;
    /// The line has no text.
    pub const EMPTY: u16 = 1 << 1;
    /// The alternate screen was left right before this line.
    pub const ALT_EXIT: u16 = 1 << 2;
    /// The program cleared scrollback (`CSI 3J`) or reset (`RIS`) right before this line.
    pub const CLEAR_BOUNDARY: u16 = 1 << 3;
    /// Lines went missing right before this line (a pruned row, or the buffer was full).
    pub const GAP_BEFORE: u16 = 1 << 4;
    /// The program had grapheme clustering (DEC mode 2027) off when the line was read, so a joined character (a ZWJ
    /// emoji, a skin tone, a flag, a conjunct) was split into the cells the terminal made of it, and the line's
    /// width bitmap follows those cells. A reader lays the line out with the mode off too. Only lines with text
    /// outside ASCII carry it. Older cores ignore the bit.
    // TEST: history/reflow/tests.rs[reflow_and_stored_height_agree_when_source_disabled_mode_2027]
    pub const NO_CLUSTER: u16 = 1 << 5;
}

/// A flush happens when the open batch holds this many encoded bytes...
pub const BATCH_BYTES: usize = 256 * 1024;
/// ...or this many lines.
pub const BATCH_LINES: usize = 4096;
/// The most RAM one terminal's open and sealed batches may hold.
pub const BUFFER_CAP: usize = 8 * 1024 * 1024;
/// A segment is closed when its `.text` and `.style` reach this size, so `u32` offsets suffice.
pub const SEGMENT_BYTES: u64 = 16 * 1024 * 1024;
/// The smallest segment a small disk limit shrinks segments to (`Options::limited`).
pub const MIN_SEGMENT_BYTES: u64 = 1024 * 1024;
/// The most disk one terminal's history may take unless `history_disk_mb` says otherwise.
pub const DISK_BYTES: u64 = 64 * 1024 * 1024;
/// The most disk all terminals' histories together may take unless `history_disk_total_mb` says otherwise.
pub const DISK_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// One logical line, encoded and ready to store. The store does not look inside `style`.
pub struct Line {
    /// UTF-8 taken from the grid cells, without the trailing `\n` (and with no `\n` inside).
    pub text: Vec<u8>,
    /// The line's run table, style dictionary, links and width bitmap.
    pub style: Vec<u8>,
    /// Terminal columns the line takes.
    pub display_cols: u32,
    /// `flags::*` bits.
    pub flags: u16,
}

/// A line read back from disk or from the buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stored {
    /// Position in the terminal's history, counted from the first line ever stored.
    pub seq: u64,
    /// `flags::*` bits.
    pub flags: u16,
    pub display_cols: u32,
    pub text: String,
    /// The line's style blob as `line::encode` made it; empty for a line of plain default cells.
    pub style: Vec<u8>,
}

#[cfg(test)]
mod tests;
