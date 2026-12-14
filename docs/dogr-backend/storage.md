# dogr-backend: Storage, Extraction and Crash Recovery

> Part of the [dogr-backend design](README.md). Section [3](#3-persistent-storage-vt-extraction-and-crash-recovery-dogr-backend).

---

## 3. Persistent Storage, VT Extraction, and Crash Recovery (`dogr-backend`)

### 3.1 Primary vs. Alternate Screen and Mutable Viewport Semantics

Primary-screen output is **not** append-only at `\n`: inline TUIs (`cargo`, `docker compose`, coding agents, multi-line `readline` prompts) move the cursor up (`CSI n A`), erase lines (`CSI 2K` / `CSI J`) or use scroll regions (`DECSTBM`) to rewrite rows inside the active screen. Flushing at `\n` would put transient redraws on disk. A program whose dynamic area is taller than the screen still pushes frames into scrollback, exactly as in any terminal; history matches what `libghostty-vt` scrollback would show, no more and no less.

`libghostty-vt` has no row-eviction callback, so extraction works like this:

1. **Mutable active screen in memory.** The live `libghostty-vt` instance owns the active screen. Disable `GHOSTTY_TERMINAL_OPT_RESIZE_PULL_SCROLLBACK` so growing the terminal never pulls exported rows back into the active screen.
2. **Export through a tracked grid ref** (`vendor/ghostty/include/ghostty/vt/grid_ref_tracked.h`). One `GhosttyTrackedGridRef` per terminal marks the first row not yet exported. It stays bound to the primary screen's page list even while the alternate screen is active. After feeding PTY bytes, the extractor walks the primary scrollback rows between the ref and the top of the active screen. The rules below are mandatory, because each one closes a way to lose or duplicate lines:
   - **(a) Commit only complete logical lines.** A logical line is complete when its last row has no `GHOSTTY_ROW_DATA_WRAP`. If the last scrollback row still wraps into the active screen, the line stays pending and the ref does not move past it. The same rule keeps a soft-wrapped line that `libghostty-vt` may still unwrap into view after a resize (even with `RESIZE_PULL_SCROLLBACK` off) from being exported twice.
   - **(b) Feed in slices.** One holder chunk is up to 8 KiB (`holder/output.rs:8`) and can scroll thousands of rows (8 KiB of `\n`), more than the default 5 MiB of in-memory scrollback holds at wide `cols`. The screen is fed in slices of at most `S` bytes (initial `S = 512`) and the extractor runs after every slice. While history is on, in-memory scrollback (`history_mb`) is never below 4 MiB. Both numbers are tunable; rule (c) is the safety net.
   - **(c) A lost ref is a gap, not a crash.** Pruning, `RIS` and `CSI 3J` can make `ghostty_tracked_grid_ref_has_value()` return false (`grid_ref.h`). The extractor then moves the ref to the top of the active screen and flags the next committed line `CLEAR_BOUNDARY` when the relay saw `CSI 3J` / `RIS` in that slice, otherwise `GAP_BEFORE`. Disk history is never rewritten.
   - **(d) Read cells once.** Each row is read through `ghostty_grid_ref_*`: cell text and graphemes, style, wide flags (the cell width as measured by libghostty), and OSC 8 URIs. `crates/ghostty-vt/src/lib.rs` currently wraps only `ghostty_terminal_grid_ref` and `ghostty_grid_ref_row`, so Phase 1a adds the tracked-ref functions and these readers to the wrapper.
   - **(e) Flags are attached to lines.** `CLEAR_BOUNDARY` and `GAP_BEFORE` are flag bits on the first line committed afterwards. They are not separate records and consume no `seq`.
3. **Alternate screen (`vim`, `claude`, `htop`).** Alternate-screen redraws never enter history or the text files. Only the exit boundary (`ALT_EXIT`) is recorded. Wheel events inside a live alternate screen keep going to the application.
4. **Unified read view.** Every `terminal.history.*` call reads `[committed disk segments] + [write buffer, not yet on disk] + [pending_rows + current primary active screen]`.
   - Sequence invariants: `disk_next_seq <= committed_next_seq == live_start_seq`. Both `pending_rows` (an unfinished wrapped logical line straddling scrollback and active row 0 under rule (a)) and the active-screen rows receive virtual, monotonic `seq` values starting at `live_start_seq`. Only rows up to the larger of the cursor row and the last non-blank row count, so blank rows below the cursor never inflate the total.
   - Rows with `seq >= live_start_seq` are **volatile**: a redraw can change their content until the logical line finishes and scrolls off, at which point it is committed under the same `seq`. Responses expose `live_start_seq` so clients know which rows can still change.
5. **What a stored line contains.** Trailing default-style blanks are trimmed. Blank cells that carry a background color (erase-with-background, full-width status or diff bars) are kept as styled space runs of fixed width; they do not stretch when `cols` grows.
6. **In-memory scrollback stays.** `history_mb` still feeds `hc attach` history, snapshots and the extractor's slack. `terminal.read lines=N` (`api.rs:435`, `how: "history"`) reads the unified view from Phase 1a on so agents see beyond the in-memory limit; because reading disk history cannot hold `core.lock()`, `terminal.read` snapshots handles under the lock and reads on `spawn_blocking`. Existing documented caps (such as `FINISHED_LINES = 1000` for finished terminals) stay unchanged unless revised explicitly with maintainer agreement.

### 3.2 Rotating Segment Layout

Under `<state>/history/<terminal_id>/` (directory mode `0700`, file mode `0600`, consistent with `docs/security.md`). Every file starts with a 16-byte header (`magic`, `kind`, `version: u16`, `start_seq: u64`) so the format can change later.

| File | Format | Purpose |
| --- | --- | --- |
| **`ckpt`** | Atomically replaced. Header: `cols`, `rows`, `committed_next_seq: u64`, `holder_raw_offset: u64`, `pending_rows: u32` (scrollback rows between the tracked ref and the active screen), `alt_screen: bool`. Payload: lightweight `O(screen + pending_rows)` VT state of the primary screen (and active alt-screen if `alt_screen` is set) without snapshotting older scrollback | Crash recovery point (section [3.5](#35-checkpoints-lifecycle-handover-crash-recovery-and-cleanup)) |
| **`seg_<start_seq>.idx`** | Fixed 24-byte little-endian records, one per logical line: `text_off: u32`, `text_len: u32`, `style_off: u32`, `style_len: u32`, `display_cols: u32`, `flags: u16`, `pad: u16`. `seq` is implied: `start_seq + record index`. Flags: `HAS_WIDE`, `EMPTY`, `ALT_EXIT`, `CLEAR_BOUNDARY`, `GAP_BEFORE` | `O(1)` lookup; commit log for crash consistency; source of the in-RAM metrics index |
| **`seg_<start_seq>.text`** | UTF-8 logical lines, `\n`-terminated, taken straight from grid cells (no ANSI, no `\r` noise to strip) | Search reads only this file; fetch reads it for run text |
| **`seg_<start_seq>.style`** | Per line: run table `(byte_len, style_id)`, a per-line style dictionary (`Default` / `Ansi(0..255)` / `Rgb(r,g,b)`, attribute flags, optional `uc` underline color for SGR 58), OSC 8 URIs, and for `HAS_WIDE` lines a cell-width bitmap (**1 bit per cell entry**: `0` = 1-cell narrow entry, `1` = 2-cell wide entry) | Server-side reflow that keeps the client's theme; widths come from libghostty, so no second Unicode width table can disagree |

Segments rotate when `.text` + `.style` reach 16 MiB (configurable), so u32 offsets suffice. The segment list is the directory listing sorted by `start_seq`; a segment ends at `start_seq + idx_records`. There is no manifest, so there is no second source of truth to repair.

### 3.3 Write Buffer and Batched Writes

The extractor never writes to disk. It encodes each finished logical line (`.text` bytes, `.style` bytes, `display_cols`, flags) and appends it to a per-terminal **write buffer** in RAM. The dedicated writer thread (section [5.1](runtime.md#51-single-threaded-runtime-and-lock-discipline)) moves the buffer to disk in large batches, only at the moments listed below.

- **Open batch.** The lines being collected. The extractor appends to it under the core lock; this is a memory copy bounded by one slice (section [3.1](#31-primary-vs-alternate-screen-and-mutable-viewport-semantics)).
- **Sealed batch.** A full or flushed open batch becomes an immutable `Arc<Batch>` and is handed to the writer by a non-blocking channel send, and a new open batch starts at once. The writer takes sealed batches in order and merges a backlog of several into one write.
- **One write per file per batch.** For each batch the writer issues one `write_all` each to `.text`, `.style` and then `.idx` (the order of section [3.4](#34-crash-consistency-durability-and-eviction)), however many lines the batch holds. A burst costs one write per about 256 KiB instead of one per slice.
- **Readers see the buffer.** The unified view (section [3.1](#31-primary-vs-alternate-screen-and-mutable-viewport-semantics)) reads open and sealed batches from RAM, so a line is visible before it is on disk and a flush is never needed to serve a read. The writer drops a batch and advances `disk_next_seq` in one lock hold, so a reader sees every line exactly once, from disk or from the buffer.

When the buffer is flushed (the numbers are constants in the code, not settings):

| Trigger | What is flushed | fsync |
| --- | --- | --- |
| **Full**: the open batch holds at least 256 KiB of encoded lines or 4096 lines | that batch | no |
| **Checkpoint**: every 256 KiB of raw output and on every PTY resize (section [3.5](#35-checkpoints-lifecycle-handover-crash-recovery-and-cleanup)) | everything up to `committed_next_seq`, behind a barrier | yes |
| **Quiet**: no output for 2 s, and lines or output exist since the last checkpoint (driven by the writer thread's timeout or a single per-core Tokio sweep, never inside `read_holder`) | everything, followed by one checkpoint | yes |
| **Segment rotation**: the segment reached 16 MiB (section [3.2](#32-rotating-segment-layout)) | the batch, then the closed segment is fsynced | yes |
| **Handover, `server.restart`, core shutdown** (section [3.5](#35-checkpoints-lifecycle-handover-crash-recovery-and-cleanup)) | everything | yes |
| **Terminal finished** (`record_finish`) | everything, including the remaining active-screen lines | yes |
| **`terminal.rm`, history turned off** | nothing: the buffer is discarded with the directory | no |

Properties this design relies on:

- **A flush without fsync reaches only the OS page cache.** That survives a core crash or `kill -9`; power loss between fsyncs is best effort (section [3.4](#34-crash-consistency-durability-and-eviction)).
- **Nothing in the buffer is irreplaceable.** Every buffered line comes from raw output after the last checkpoint, and the holder still has those bytes. Crash recovery replays them (section [3.5](#35-checkpoints-lifecycle-handover-crash-recovery-and-cleanup)), so a crash with a full buffer loses nothing as long as the checkpoint is inside the holder's tail. The buffer is a performance tool, not a durability promise.
- **Memory is bounded.** The open batch and the sealed batches together never exceed 8 MiB per terminal (section [3.6](#36-limits-and-privacy)).
- **A failed write keeps the batch.** The writer cuts `.text` and `.style` back to the end of the last complete `.idx` record, retries with backoff (1 s, doubling, up to 30 s), and keeps the batch visible to readers. While the buffer is full, new lines are dropped before they get a `seq` (section [3.6](#36-limits-and-privacy)). Lines that already have a `seq` are never dropped, so `seq` has no holes.

### 3.4 Crash Consistency, Durability, and Eviction

- **Write order.** For each batch the writer appends to `.text` and `.style` first and appends the complete `.idx` records **last**.
- **Durability levels.** Ordering makes a core crash or `kill -9` safe: data already in the page cache survives. Power loss is best effort between fsyncs. The writer fsyncs `.text`, `.style`, then `.idx` only at the fsync points of section [3.3](#33-write-buffer-and-batched-writes), never after a plain size-triggered flush.
- **Recovery of the newest segment.** Drop a partial trailing `.idx` record; then drop trailing records whose `text_off + text_len` or `style_off + style_len` lies beyond the file ends; then truncate `.text` and `.style` to the end of the last valid record. A bad header magic or version makes the segment unreadable, and the terminal reports history `state: "gap"`. There are no per-record checksums by design; bit rot is out of scope.
- **Front eviction (Windows-safe).** When a terminal exceeds its budget (section [3.6](#36-limits-and-privacy)), delete the oldest whole segment(s); `seq` stays monotonic and is never reused. Readers hold `Arc<SegmentHandle>`; the file is unlinked only after the last reader drops it (behind `platform/`), which avoids `ERROR_SHARING_VIOLATION` when eviction overlaps a search or fetch.

### 3.5 Checkpoints, Lifecycle, Handover, Crash Recovery, and Cleanup

**Why checkpoints are needed.** After a crash the new core has no screen. Replaying the holder's tail from an arbitrary offset into a blank screen gives the wrong cursor, modes and active rows, and the rows that were on screen at that offset would never be exported. Today's crash path already knows it is guessing: it starts from `Screen::new`, replays the whole tail, and reports `screen: "inexact"` (`runtime/holders.rs:~260`). Exact history needs the screen at a known byte offset, so the core writes checkpoints.

1. **Normal operation.**
   - **Tracking `raw_offset` in core**: `proto::OUTPUT` frames carry no offset (`holder_proto.rs`), so core tracks `raw_offset` per terminal: `0` on initial `SPAWN` (and reset to `0` on kept-terminal respawn), `h.raw_offset + tail.len()` on `adopt()`, incremented by `payload.len()` on each `OUTPUT` frame. Because `Relay.held` (`relay.rs:28`) buffers incomplete escape sequences across frames without feeding them to `screen`, checkpoints are taken only at complete `OUTPUT` frame boundaries and record **`holder_raw_offset = core_raw_offset - relay.held.len() as u64`** so partial sequences are replayed intact.
   - **Initial zero checkpoint**: write (or pair with the first flushed batch) an initial `ckpt` with `committed_next_seq = 0`, `holder_raw_offset = 0`, and empty payload so a normal early batch flush (e.g., 4,096 short lines under 256 KiB) cannot leave segments on disk without a `ckpt`.
   - **Cadence**: write a checkpoint at least every 256 KiB of raw output (a quarter of `holder`'s `TAIL_BYTES`, `holder.rs:17`). Recovery works only if the checkpoint offset is still inside the holder's tail, so the cadence is derived from that 1 MiB, not chosen freely. Skip checkpoints while no output arrives, except the one written when output goes quiet (section [3.3](#33-write-buffer-and-batched-writes)).
   - **PTY resize**: write a checkpoint on user/viewer PTY resizes so replayed bytes run at the size that produced them (resizes are not in the byte stream), **skipping synthetic `adopt().nudge()` resizes** (`holders.rs:312-327`) and debouncing rapid drag resizes (~100 ms) to avoid fsync storms.
   - **`O(screen + pending_rows)` capture without `snapshot()`**: `ghostty_vt::Terminal::paint_with_reflow` (`crates/ghostty-vt/src/lib.rs:764-804`) cannot be called directly for checkpoints because (1) when `alt_screen()` is true it invokes `self.snapshot()` + `Self::restore()` over the entire 5 MiB scrollback under `core.lock()`, and (2) its `!wraps_into_screen` branch emits `rows + 1` newlines that push an extra blank row into scrollback. Instead, use a dedicated lightweight checkpoint helper:
     - On the primary screen, emit only the `pending_rows` scrollback rows (if any, with exact row count and no extra blank rows) followed by the active primary screen and modes (`O(screen + pending_rows)`).
     - On entering `alt_screen()`, cache that primary-screen payload once (the primary screen is frozen while in alternate mode). Any checkpoint while `alt_screen()` stays true reuses the cached primary payload plus only the active alternate screen (`O(screen)`), never touching older scrollback.
   - **Ordering**: under the state lock capture the header and payload; seal the open batch and put a barrier behind it in the writer's queue; once the writer has flushed and fsynced every line up to `committed_next_seq`, write `ckpt.tmp` and rename it. A checkpoint therefore never refers to lines that are not on disk.
2. **Planned restart (`server.restart` / `Core::handover`).** `handover()` seals the open batch, drains the writer, fsyncs, and writes a checkpoint header with `holder_raw_offset = saved_offset` next to the existing full snapshot `<state>/screens/<addr>.snap` (`runtime.rs:607`). Adoption restores that snapshot as today, places the tracked ref `pending_rows` rows above the top of the active screen, and replays `tail[saved_offset - raw_offset..]`. The existing exact path stays exact: zero lines lost or duplicated.
3. **Unplanned crash.** Inspect `ckpt` and compare with the holder's tail start `h.raw_offset`:
   - **Cut-back helper (`cut_back_to(seq)`)**: if `seq == 0`, delete all segment files; otherwise delete segments with `start_seq >= seq` and truncate the three files of the newest remaining segment (if any) to the end of record `seq - 1`. If all prior segments were previously evicted so none remain on disk, the next segment created after recovery **must** start at `seq` (never `0`) so `seq` stays strictly monotonic.
   - **`ckpt` present and `ckpt.holder_raw_offset >= h.raw_offset` (exact history recovery)**:
     1. Run `cut_back_to(ckpt.committed_next_seq)` (lines flushed past the checkpoint will be reproduced by replay).
     2. Create the screen at `ckpt.cols × ckpt.rows` and load the checkpoint payload (restoring the primary screen and, if `ckpt.alt_screen`, switching into and painting the alt screen).
     3. **Place `GhosttyTrackedGridRef` before resizing**: because the checkpoint payload contains only `pending_rows` of primary scrollback and nothing older, anchor the ref at primary scrollback row `0` when `pending_rows > 0`, or at primary active row `0` when `pending_rows == 0`.
     4. **Then** resize the screen to the holder's current `h.cols × h.rows` (the tracked ref moves automatically with reflow).
     5. Replay `tail[(ckpt.holder_raw_offset - h.raw_offset)..]` and discard generated replies (answered before the crash). History has no gap and no duplicates; `screen` still reports `"inexact"` because parser state such as partial sequences is not in `ckpt`.
   - **`ckpt` present and `ckpt.holder_raw_offset < h.raw_offset` (gap)**: output outran the holder's 1 MiB tail. Replay starts at `h.raw_offset` and does **not** reproduce `[ckpt.holder_raw_offset, h.raw_offset)`; we still run `cut_back_to(ckpt.committed_next_seq)` as an intentional trade-off (widening an already-existing gap by at most ~256 KiB in exchange for guaranteeing zero duplicate lines if a batch had flushed past `h.raw_offset`). Replay the full tail into a new screen as today and flag the first line committed afterwards `GAP_BEFORE`.
   - **No `ckpt` and `h.raw_offset == 0`**: the holder still holds the entire byte stream from offset `0` (including if an early segment was flushed before the first checkpoint finished). Run `cut_back_to(0)` and replay the full tail from offset `0` with `committed_next_seq = 0`: zero duplicates and no false `GAP_BEFORE`.
   - **No `ckpt`, `h.raw_offset > 0`**: if no segments exist, treat as a gap from offset `0` and replay the full tail with `GAP_BEFORE`; if segments exist (`ckpt` was lost or damaged), keep the segments as they are, replay the full tail, and flag the first line committed afterwards `GAP_BEFORE`.
4. **Kept-terminal respawn (`crates/herdr-core/src/kept.rs`).** When a `--keep` terminal loses its holder and `recover_kept` spawns a replacement process under the same `terminal_id`, the new holder's `raw_offset` starts back at `0` and `st.screens[id]` is replaced:
   - Before spawning, flush any remaining lines from the old screen, **delete the old `ckpt`** (so a stale megabyte-scale `holder_raw_offset` is never matched against the new holder), reset `core_raw_offset = 0`, and keep `committed_next_seq` monotonic (never reset `seq`).
   - When `restore_screen` replays `old.replay()` into the fresh `Screen`, anchor the new `GhosttyTrackedGridRef` **after** writing `old.replay()` so already-persisted lines are not re-exported as duplicates, and flag the first newly committed line with `GAP_BEFORE`.
5. **Finished terminals.** On `record_finish`, flush the write buffer and the remaining active-screen lines so `terminal.history.*` keeps working on finished terminals (unlike `terminal.attach`, which rejects them). Delete `ckpt`; it is no longer needed.
6. **Cleanup.** Delete `<state>/history/<terminal_id>/` in `Core::remove()` (covers `terminal.rm`, `--rm` ephemeral runs and retention `prune()`). Add `"history"` to `CLONE_FORGETS` (`server.rs:161`) so cloned machine disks never inherit another machine's history.

### 3.6 Limits and Privacy

History keeps terminal output on disk beyond the life of the terminal, including any secret that gets printed. `docs/security.md` already warns that saved screens may contain secrets; this plan lengthens how long they exist, so it adds hard limits:

| Setting | Proposed default | Effect |
| --- | --- | --- |
| `history_disk_mb` (per terminal) | 256 | Oldest whole segments are evicted past this size; `0` turns history off for that terminal |
| `history_disk_total_mb` (all terminals) | 4096 | Past this size, the oldest segments of finished terminals go first, then of live ones |
| Write buffer (open and sealed batches) | 8 MiB of encoded lines per terminal | If the writer cannot keep up (slow disk) or keeps failing (disk full, permission), the buffer fills. The core never waits: new lines that cannot be buffered are dropped **before** they get a `seq`, the next line that fits is flagged `GAP_BEFORE`, and `metrics.state` reports `"gap"` until writes succeed again |

`security.md` must describe the new directory, the limits, and that `terminal.rm` deletes the history.
