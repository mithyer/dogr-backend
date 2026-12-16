//! The checkpoint file of a history folder, and the rule for when the writer may write it.
//!
//! A checkpoint is a screen payload (`ghostty_vt::Terminal::checkpoint_*`) plus where it sits in the history and in
//! the holder's raw output, so a later run can rebuild the screen from it and replay only the output after it (see
//! `docs/dogr-backend/storage.md` 3.5). The core takes the payload under its lock; this module only holds it, orders
//! it against the lines and writes it. It never touches a screen.
//!
//! The file is `ckpt`: the common 16-byte header (`start_seq` = `committed_next_seq`), then the fields of [`Ckpt`] in
//! little-endian order, then the payload. It is written to `ckpt.tmp`, fsynced and renamed, so it is whole or absent.

use super::store;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// The file name inside a history folder.
pub const FILE: &str = "ckpt";

/// A resize capture waits this long for a further resize before it is written, so dragging a window edge writes one
/// checkpoint at the end of the drag, not one per frame.
pub const RESIZE_DELAY: Duration = Duration::from_millis(100);

/// Bytes between the header and the payload.
const FIXED_LEN: usize = 2 + 2 + 8 + 4 + 4 + 1 + 4 + 4;
/// Bits of the flags byte.
const ALT_SCREEN: u8 = 1 << 0;
const ALT_PAINTED: u8 = 1 << 1;

/// One checkpoint: what is needed to rebuild a screen and where to continue from.
// TEST: history/ckpt/tests.rs[a_checkpoint_survives_a_round_trip_through_the_file]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ckpt {
    /// Size of the screen the payload rebuilds (the size it was captured at).
    pub cols: u16,
    pub rows: u16,
    /// Every line below this seq was exported when the payload was taken, and none from it on. The writer holds the
    /// checkpoint back until all of them are on disk.
    pub committed_next_seq: u64,
    /// Where in the holder's raw output the payload ends: a replay of the output from here continues the screen.
    pub holder_raw_offset: u64,
    /// How many of the payload's scrollback rows are not exported yet (the mark is that far above the active screen).
    pub pending_rows: u32,
    /// The active-screen row where export continues when `pending_rows` is 0.
    pub ref_row: u32,
    /// The screen was on the alternate buffer when taken. The payload then holds the primary screen hidden behind it.
    pub alt_screen: bool,
    /// The payload also paints the alternate screen. False when it was resized after the program entered it: the
    /// payload is the hidden primary screen at its old size (`cols` x `rows`) and the alternate one is not in it.
    pub alt_painted: bool,
    /// The bytes that rebuild the screen.
    pub payload: Vec<u8>,
    /// How much of `payload` rebuilds the primary screen: when the alternate screen is painted too, that comes
    /// after. A run that continues exporting needs the primary screen alone first, because the alternate one has no
    /// scrollback to place the mark in.
    pub primary_len: u32,
}

/// Why a checkpoint was taken; it decides when it may be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A new epoch of the history (a terminal that just started): the writer writes it before any line of the epoch,
    /// so an older checkpoint never sits next to newer lines.
    Epoch,
    /// The screen was resized: written once the resizing stops (`RESIZE_DELAY`).
    Resize,
    /// Enough output went by, or output went quiet: written as soon as its lines are on disk.
    Cadence,
}

impl Ckpt {
    /// The bytes of the file.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(store::HEADER_LEN as usize + FIXED_LEN + self.payload.len());
        out.extend_from_slice(&store::header(store::KIND_CKPT, self.committed_next_seq));
        out.extend_from_slice(&self.cols.to_le_bytes());
        out.extend_from_slice(&self.rows.to_le_bytes());
        out.extend_from_slice(&self.holder_raw_offset.to_le_bytes());
        out.extend_from_slice(&self.pending_rows.to_le_bytes());
        out.extend_from_slice(&self.ref_row.to_le_bytes());
        out.push(if self.alt_screen { ALT_SCREEN } else { 0 } | if self.alt_painted { ALT_PAINTED } else { 0 });
        out.extend_from_slice(&self.primary_len.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Read a checkpoint back.
    ///
    /// * `bytes` - the whole file.
    ///
    /// Returns an error when the file is torn, not a checkpoint, or of another version.
    pub fn decode(bytes: &[u8]) -> io::Result<Ckpt> {
        let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("checkpoint {what}"));
        let head = store::HEADER_LEN as usize;
        if bytes.len() < head + FIXED_LEN {
            return Err(bad("is too short"));
        }
        let committed_next_seq = u64::from_le_bytes(bytes[8..16].try_into().expect("8 bytes"));
        if bytes[..head] != store::header(store::KIND_CKPT, committed_next_seq) {
            return Err(bad("has a wrong header"));
        }
        let body = &bytes[head..];
        let u32_at = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().expect("4 bytes"));
        let (primary_len, payload_len) = (u32_at(FIXED_LEN - 8), u32_at(FIXED_LEN - 4) as usize);
        if body.len() - FIXED_LEN != payload_len || primary_len as usize > payload_len {
            return Err(bad("has a payload of the wrong length"));
        }
        Ok(Ckpt {
            cols: u16::from_le_bytes([body[0], body[1]]),
            rows: u16::from_le_bytes([body[2], body[3]]),
            committed_next_seq,
            holder_raw_offset: u64::from_le_bytes(body[4..12].try_into().expect("8 bytes")),
            pending_rows: u32_at(12),
            ref_row: u32_at(16),
            alt_screen: body[20] & ALT_SCREEN != 0,
            alt_painted: body[20] & ALT_PAINTED != 0,
            payload: body[FIXED_LEN..].to_vec(),
            primary_len,
        })
    }
}

/// Write the checkpoint of a folder: to `ckpt.tmp`, fsync, rename over `ckpt`.
///
/// * `dir` - the history folder.
/// * `ckpt` - what to write.
///
/// Returns an error when the file could not be written; the old checkpoint is then still whole.
// TEST: history/ckpt/tests.rs[a_checkpoint_survives_a_round_trip_through_the_file]
pub fn write(dir: &Path, ckpt: &Ckpt) -> io::Result<()> {
    let tmp = dir.join("ckpt.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(&ckpt.encode())?;
    file.sync_all()?;
    std::fs::rename(&tmp, dir.join(FILE))
}

/// Read the checkpoint of a folder.
///
/// * `dir` - the history folder.
///
/// Returns `None` when there is none, and an error when the file is not a whole checkpoint.
// TEST: history/ckpt/tests.rs[a_torn_file_is_an_error_not_a_checkpoint]
pub fn read(dir: &Path) -> io::Result<Option<Ckpt>> {
    match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => Ckpt::decode(&bytes).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Delete the checkpoint of a folder (and a half-written one); a missing file is fine.
///
/// * `dir` - the history folder.
pub fn remove(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(FILE));
    let _ = std::fs::remove_file(dir.join("ckpt.tmp"));
}

/// A checkpoint the core handed over and the writer has not written yet. Only the newest one is kept: each one
/// describes the whole screen, so an older one is worth nothing once a newer exists.
// TEST: history/ckpt/tests.rs
#[derive(Default)]
pub struct Slot {
    pending: Option<Pending>,
    /// A newer checkpoint that came while an epoch one was waiting. It takes the slot when the epoch one is written
    /// (see [`Slot::offer`]); the newest one wins here too.
    later: Option<Pending>,
    /// Counts offers, so `done` can tell the checkpoint that was written from a newer one that replaced it meanwhile.
    generation: u64,
}

/// The waiting checkpoint and the conditions on writing it.
struct Pending {
    ckpt: Ckpt,
    /// It is an epoch checkpoint: the lines of the epoch wait for it (see [`Slot::gate`]).
    epoch: bool,
    /// Not before this time (a resize capture waiting for the resize to stop).
    deadline: Option<Instant>,
}

impl Slot {
    /// Put a checkpoint in the slot, replacing the one waiting, except an epoch one: a checkpoint of another kind
    /// waits behind it instead, and the newest of those takes the slot once the epoch one is written.
    ///
    /// * `ckpt` - the new checkpoint; its `committed_next_seq` is already set.
    /// * `kind` - why it was taken.
    /// * `now` - the time of the call.
    // TEST: history/ckpt/tests.rs[resize_replacing_pending_epoch_keeps_epoch_gate]
    pub fn offer(&mut self, ckpt: Ckpt, kind: Kind, now: Instant) {
        let epoch = kind == Kind::Epoch;
        let next = Pending { ckpt, epoch, deadline: (kind == Kind::Resize).then_some(now + RESIZE_DELAY) };
        if self.pending.as_ref().is_some_and(|p| p.epoch) && !epoch {
            // The waiting epoch checkpoint stays: the lines of the epoch were told to wait for a checkpoint taken
            // before them, and this newer one already counts some of them, so it cannot be the one they wait for
            // (it is due only once they are on disk). It goes behind the epoch one.
            self.later = Some(next);
            return;
        }
        // A new epoch drops what waited for the old one.
        self.later = None;
        self.generation += 1;
        self.pending = Some(next);
    }

    /// The seq the writer must not write a line at, or from, until the waiting epoch checkpoint is on disk.
    ///
    /// Returns `None` when no epoch checkpoint is waiting.
    pub fn gate(&self) -> Option<u64> {
        self.pending.as_ref().filter(|p| p.epoch).map(|p| p.ckpt.committed_next_seq)
    }

    /// When the waiting checkpoint becomes due on time alone, if it waits for that.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().and_then(|p| p.deadline)
    }

    /// A copy of the waiting checkpoint when it may be written now. The slot keeps it (and its gate) until
    /// [`Slot::done`], so a write that fails is tried again and the epoch's lines go on waiting.
    ///
    /// * `now` - the time of the call.
    /// * `on_disk` - every line below this seq is on disk.
    ///
    /// Returns the checkpoint and its generation for `done` when its time came and all the lines it counts are on
    /// disk.
    pub fn due(&self, now: Instant, on_disk: u64) -> Option<(u64, Ckpt)> {
        let pending = self.pending.as_ref()?;
        if pending.ckpt.committed_next_seq > on_disk || pending.deadline.is_some_and(|d| now < d) {
            return None;
        }
        Some((self.generation, pending.ckpt.clone()))
    }

    /// The checkpoint `due` gave out is on disk: free the slot, unless a newer one came in meanwhile.
    ///
    /// * `generation` - what `due` returned with the checkpoint.
    pub fn done(&mut self, generation: u64) {
        if generation == self.generation {
            // The one that came behind an epoch checkpoint, if any, is the next to wait.
            self.pending = self.later.take();
            self.generation += 1;
        }
    }

    /// Forget the waiting checkpoints (the terminal ended, or its history is being deleted).
    pub fn clear(&mut self) {
        self.pending = None;
        self.later = None;
    }
}

#[cfg(test)]
mod tests;
