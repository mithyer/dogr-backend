//! What a core does with a history folder after a crash, decided from the checkpoint and the holder's tail alone.
//!
//! This is the deciding half: no file is read or written here (`docs/dogr-backend/storage.md` 3.5, item 3). The core
//! does what the [`Plan`] says with [`super::store::cut_dir_to`] and [`super::Tap::restore`].

use super::ckpt::Ckpt;

/// What to do with the history of one terminal the core finds running after a crash.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// Cut the folder back to this seq first: the lines after it are stored again by the replay, or (when `replay`
    /// is false) belong to output no replay reproduces, and keeping them could repeat lines.
    pub cut_to: Option<u64>,
    /// Rebuild the screen from the checkpoint and replay the holder's output from the checkpoint's offset. When
    /// false, the screen is rebuilt from the whole tail and the history says lines may be missing before it.
    pub replay: bool,
}

/// Decide how to recover one terminal.
///
/// * `ckpt` - the checkpoint in its history folder, `None` when there is none (or it could not be read).
/// * `tail_start` - the holder's raw offset of the first byte of the tail it kept (`HeldTerminal::raw_offset`).
/// * `tail_len` - how many bytes of tail the holder gave.
///
/// Returns the plan.
// TEST: history/recover.rs[tests::the_plan_follows_where_the_checkpoint_stands_in_the_tail]
pub fn plan(ckpt: Option<&Ckpt>, tail_start: u64, tail_len: u64) -> Plan {
    let Some(c) = ckpt else {
        // Nothing to rebuild from. The segments, if any, are never cut: they may hold an earlier epoch (a kept
        // terminal that was started again) that no replay can reproduce.
        return Plan { cut_to: None, replay: false };
    };
    if c.holder_raw_offset > tail_start + tail_len {
        // Within one run of a holder the checkpoint is never ahead of its output. One that is belongs to an older
        // holder process of this terminal (a kept respawn the old file outlived): it says nothing about this one.
        return Plan { cut_to: None, replay: false };
    }
    // Stale: the writer lagged and the output since outran the holder's tail. The replay then cannot reproduce the
    // lines after the checkpoint, but cutting still avoids repeating a line the writer flushed past `tail_start`.
    Plan { cut_to: Some(c.committed_next_seq), replay: c.holder_raw_offset >= tail_start }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(offset: u64) -> Ckpt {
        Ckpt {
            cols: 80,
            rows: 24,
            committed_next_seq: 7,
            holder_raw_offset: offset,
            pending_rows: 0,
            ref_row: 0,
            alt_screen: false,
            alt_painted: false,
            payload: Vec::new(),
            primary_len: 0,
        }
    }

    #[test]
    fn the_plan_follows_where_the_checkpoint_stands_in_the_tail() {
        // The tail holds raw output 1000..1500.
        for (ckpt, want, why) in [
            (None, Plan { cut_to: None, replay: false }, "no checkpoint: segments stay as they are"),
            (Some(at(1200)), Plan { cut_to: Some(7), replay: true }, "inside the tail"),
            (Some(at(1000)), Plan { cut_to: Some(7), replay: true }, "at the start of the tail"),
            (Some(at(1500)), Plan { cut_to: Some(7), replay: true }, "at the end: nothing to replay"),
            (Some(at(999)), Plan { cut_to: Some(7), replay: false }, "output outran the tail"),
            (Some(at(1501)), Plan { cut_to: None, replay: false }, "ahead of the holder: another holder's"),
        ] {
            assert_eq!(plan(ckpt.as_ref(), 1000, 500), want, "{why}");
        }
    }
}
