# dogr-backend Architecture and Migration Plan

> Status: Revised design proposal, rev 3 (based on the `mithyer/herdr-core` fork, targeting `dogr-desktop` and multi-frontend workflows)
>
> Naming: "dogr-backend" is the product name of this fork. The crate and binary stay `herdr-core` / `hc`; nothing in this plan renames them.

This document specifies the architectural transition from `herdr-core` to `dogr-backend`: storage and VT extraction, checkpointed crash recovery, exact wide-character reflow metrics, anchor-based pagination with RLE styled encoding, decoupled multi-viewer sizing, remote/concurrency boundaries, disk-backed search, and the `dogr-desktop` interface contract. Section 9 orders the work, section 10 lists what is still undecided.

---

## 1. Background and Goals

### 1.1 Current Limitations in `herdr-core` and `dogr-desktop`

| Dimension | Current Implementation | Limitations |
| --- | --- | --- |
| **Content storage** | `holder` keeps a 1 MiB circular tail buffer `Term.tail` (`crates/herdr-core/src/holder.rs`); `core` holds an in-memory `libghostty-vt` screen in `State.screens` capped by default at 5 MiB (`history_mb`), persisting `<state>/screens/<addr>.snap` only on exit or handover (`crates/herdr-core/src/runtime.rs`) | Scrollback older than 5 MiB is evicted and lost; history cannot serve as a durable, searchable archive |
| **Fetching and display** | `dogr-desktop` hardcodes `HISTORY_LINES = 2000` in `terminal.attach` (`crates/dogr-app/src/attached_io.rs`) and maintains a second local `libghostty-vt` in `dogr-term` capped at 10,000 lines / 10 MB (`crates/dogr-term/src/vt.rs`) | Output prior to the latest 2,000 lines cannot be viewed on attach or reconnect; clients duplicate scrollback memory |
| **Multi-viewer sizing** | `herdr-core` already supports `size_control` / `leads` (`crates/herdr-core/src/viewers.rs`), but `attach`, `viewer_input`, `viewer_resize`, and `viewer_focus` all call `apply_size()` to take leadership; on the desktop side, `on_focus(true, true)` returns `OnFocus::Claim` (`attached_io.rs`) and clicking the screen calls `take_size()` (`crates/dogr-term/src/view.rs`) | Focusing a pane, clicking to select text, or dragging a scrollbar steals the shared PTY grid and triggers `SIGWINCH` reflows on other windows/devices |
| **Scrolling and search** | Scrollbar metrics and text search depend on the frontend's local in-memory `libghostty-vt` (`crates/dogr-term/src/view.rs`, `crates/dogr-app/src/find.rs`) | Prevents sparse virtualized scrollbar jumping with async loading and full-history disk search |

### 1.2 Target Architecture Goals

1. **Durable disk-backed history**: `dogr-backend` persists finalized primary-screen lines in rotating on-disk segments, surviving backend restarts and outliving process exit until removed or pruned.
2. **Exact per-viewer reflow and scroll metrics**: `dogr-backend` computes exact wrapped visual row counts (including CJK/Emoji wide characters) for each viewer's `cols` from an in-RAM index, without disk reads and without reading line payloads.
3. **Anchor-based pagination with theme-preserving RLE spans**: History slices return immutable logical anchors and run-length-encoded (RLE) styled spans with semantic colors so payloads stay compact and frontends keep independent themes.
4. **Seamless live/history boundary**: `terminal.attach` remains non-preemptive and raw-byte-compatible for live viewing, while all `terminal.history.*` queries present one unified view over immutable disk segments plus the live active screen.
5. **Decoupled focus and explicit PTY controller preemption**: Focusing, scrolling, or selecting text never steals PTY dimensions (while preserving `DEC 1004` focus reporting); interactive control is claimed explicitly via `terminal.claim_size`.
6. **Virtualized async rendering and disk search**: Dragging into uncached ranges paints blank placeholders immediately, debounces/cancels stale fetches, and searches both live output and the on-disk text backwards with drift-free jumping.
7. **Fork isolation and backwards compatibility**: New capabilities live in an isolated `crates/herdr-core/src/history/` module, follow `herdr-core`'s `terminal.*` RPC conventions, forward cleanly across remote SSH/P2P hops, and stay opt-in behind `hello.features` so CLI `hc attach` and vanilla `herdr-core` peers continue working unchanged.
8. **Bounded and switchable**: history has per-terminal and global disk limits and can be turned off (`history_disk_mb = 0`); a slow or full disk degrades history with an explicit gap marker and never blocks live terminals (sections 3.5 and 5.1).

---

## 2. Overall Architecture and Responsibility Split

```text
  [Child Process] ──▶ [OS PTY] ──▶ [holder process: keeps the last 1 MiB of raw output]
                                        │ raw PTY bytes (chunks of TURN = 8 KiB)
                                        ▼
        ┌─────────────────────────────────────────────────────────────────┐
        │                    dogr-backend (core fork)                     │
        │  1. Live VT (libghostty-vt): the active screen stays mutable    │
        │     └─ a tracked grid ref marks the last exported row           │
        │  2. History engine (crates/herdr-core/src/history/)             │
        │     ├─ ckpt              crash recovery point (offset + screen) │
        │     ├─ seg_<seq>.text    plain UTF-8 logical lines              │
        │     ├─ seg_<seq>.style   style runs, links, cell widths         │
        │     └─ seg_<seq>.idx     fixed-width index (commit log)         │
        │  3. In-RAM metrics index: display_cols + wide-cell bitmaps      │
        │  4. Unified view = [disk segments] + [writer queue] + [live screen]
        │  5. RPC (terminal.* namespace)                                  │
        │     ├─ terminal.attach           raw live stream (Follow)       │
        │     ├─ terminal.history.metrics  exact total_visual_rows        │
        │     ├─ terminal.history.fetch    RLE styled page slices         │
        │     ├─ terminal.history.copy     cross-page / live copy         │
        │     ├─ terminal.history.search   cancellable stream search      │
        │     └─ terminal.claim_size       explicit PTY controller        │
        └────────────┬──────────────────────────────┬─────────────────────┘
                     │ per-viewer reflow & RLE      │ streamed matches
   ┌─────────────────┼──────────────────┬───────────┼────────────┐
   ▼                 ▼                  ▼                        ▼
 [dogr-desktop     [dogr-desktop      [other clients]      [CLI / agents]
  main window]      split / float]     (non-controller)     (legacy attach)
  controller        non-controller
  PTY = 140 cols

  Follow  mode (live bottom): raw stream into a local VT that always has the PTY grid size.
                              The controller sees it 1:1; non-controllers see it scaled or panned.
  History mode (scrolled up): each viewer picks its own cols (140 / 60 / 45); the backend reflows.
  Find panel:                 bounded preview list ─▶ click {seq, byte_range} ─▶ jump to the exact sub_wrap
```

### Component Ownership Table

| Capability | Owner | Responsibilities |
| --- | --- | --- |
| **PTY ownership & crash isolation** | `holder` (reused) | Keep the dual-process model of `crates/herdr-core/src/holder.rs` so child programs survive backend restarts and upgrades |
| **VT extraction & segmented persistence** | **`dogr-backend`** (`src/history/`) | Keep the active screen mutable in `libghostty-vt`; export complete logical lines once they are fully in scrollback; write rotating segments and checkpoints on a dedicated writer thread |
| **Unified anchor & pagination API** | **`dogr-backend`** | Serve `before`, `after`, `around` and `tail` slices across disk segments, the writer queue and the live screen; encode styled spans with semantic colors |
| **Exact scroll metrics** | **`dogr-backend`** (compute)<br>**`dogr-desktop`** (draw) | Backend keeps the in-RAM index (`display_cols`, wide-cell bitmaps) and per-`cols` prefix sums; frontend `scrollbar.rs` maps `u64` rows to thumb geometry in `f64` |
| **Multi-viewer sizing & preemption** | **`dogr-backend`** (arbitrate)<br>**`dogr-desktop`** (adapt & claim) | Decouple focus (`DEC 1004`) from size ownership; change the PTY size only on an explicit `terminal.claim_size`; non-controllers show the controller's grid scaled or panned in Follow mode |
| **Virtualized viewport & async painting** | **`dogr-desktop`** (`dogr-term`) | Render the live screen in `Follow` mode; keep a sparse anchor-indexed page cache, blank placeholders, anchor selection and link detection in `History` mode |
| **Disk search, previews & jumping** | **`dogr-backend`** (search)<br>**`dogr-desktop`** (UI) | Search the live screen and `seg_*.text` backwards on blocking workers with cooperative cancellation; stream bounded previews with exact `{seq, byte_start, byte_end}` |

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
4. **Unified read view.** Every `terminal.history.*` call reads `[committed disk segments] + [unflushed writer queue] + [current primary active screen]`.
   - Lines of the active screen get virtual, monotonic `seq` values starting at `committed_next_seq`. Only rows up to the larger of the cursor row and the last non-blank row count, so blank rows below the cursor never inflate the total.
   - Those lines are **volatile**: a redraw can change the content behind a `seq` until the line scrolls off, at which point it is committed under the same `seq`. Responses expose `live_start_seq` so clients know which rows can still change.
5. **What a stored line contains.** Trailing default-style blanks are trimmed. Blank cells that carry a background color (erase-with-background, full-width status or diff bars) are kept as styled space runs of fixed width; they do not stretch when `cols` grows.
6. **In-memory scrollback stays.** `history_mb` still feeds `hc attach` history, snapshots and the extractor's slack. `terminal.read lines=N` (`api.rs:140`, `how: "history"`) reads the unified view, so agents see beyond the in-memory limit from Phase 1a on.

### 3.2 Rotating Segment Layout

Under `<state>/history/<terminal_id>/` (directory mode `0700`, file mode `0600`, consistent with `docs/security.md`). Every file starts with a 16-byte header (`magic`, `kind`, `version: u16`, `start_seq: u64`) so the format can change later.

| File | Format | Purpose |
| --- | --- | --- |
| **`ckpt`** | Atomically replaced. Header: `cols`, `rows`, `committed_next_seq: u64`, `holder_raw_offset: u64`, `pending_rows: u32` (scrollback rows between the tracked ref and the active screen). Payload: `paint_with_reflow(pending_rows, true)` bytes of the screen at that offset | Crash recovery point (section 3.4) |
| **`seg_<start_seq>.idx`** | Fixed 24-byte little-endian records, one per logical line: `text_off: u32`, `text_len: u32`, `style_off: u32`, `style_len: u32`, `display_cols: u32`, `flags: u16`, `pad: u16`. `seq` is implied: `start_seq + record index`. Flags: `HAS_WIDE`, `EMPTY`, `ALT_EXIT`, `CLEAR_BOUNDARY`, `GAP_BEFORE` | `O(1)` lookup; commit log for crash consistency; source of the in-RAM metrics index |
| **`seg_<start_seq>.text`** | UTF-8 logical lines, `\n`-terminated, taken straight from grid cells (no ANSI, no `\r` noise to strip) | Search reads only this file; fetch reads it for run text |
| **`seg_<start_seq>.style`** | Per line: run table `(byte_len, style_id)`, a per-line style dictionary (`Default` / `Ansi(0..255)` / `Rgb(r,g,b)` plus attribute flags), OSC 8 URIs, and for `HAS_WIDE` lines a cell-width bitmap (1 bit per display cell) | Server-side reflow that keeps the client's theme; widths come from libghostty, so no second Unicode width table can disagree |

Segments rotate when `.text` + `.style` reach 16 MiB (configurable), so u32 offsets suffice. The segment list is the directory listing sorted by `start_seq`; a segment ends at `start_seq + idx_records`. There is no manifest, so there is no second source of truth to repair.

### 3.3 Crash Consistency, Durability, and Eviction

- **Write order.** For each batch the writer appends to `.text` and `.style` first and appends the complete `.idx` records **last**.
- **Durability levels.** Ordering makes a core crash or `kill -9` safe: data already in the page cache survives. Power loss is best effort between fsyncs. The writer fsyncs `.text`, `.style`, then `.idx` on segment rotation, on every checkpoint and on handover.
- **Recovery of the newest segment.** Drop a partial trailing `.idx` record; then drop trailing records whose `text_off + text_len` or `style_off + style_len` lies beyond the file ends; then truncate `.text` and `.style` to the end of the last valid record. A bad header magic or version makes the segment unreadable, and the terminal reports history `state: "gap"`. There are no per-record checksums by design; bit rot is out of scope.
- **Front eviction (Windows-safe).** When a terminal exceeds its budget (section 3.5), delete the oldest whole segment(s); `seq` stays monotonic and is never reused. Readers hold `Arc<SegmentHandle>`; the file is unlinked only after the last reader drops it (behind `platform/`), which avoids `ERROR_SHARING_VIOLATION` when eviction overlaps a search or fetch.

### 3.4 Checkpoints, Lifecycle, Handover, Crash Recovery, and Cleanup

**Why checkpoints are needed.** After a crash the new core has no screen. Replaying the holder's tail from an arbitrary offset into a blank screen gives the wrong cursor, modes and active rows, and the rows that were on screen at that offset would never be exported. Today's crash path already knows it is guessing: it starts from `Screen::new`, replays the whole tail, and reports `screen: "inexact"` (`runtime/holders.rs:~260`). Exact history needs the screen at a known byte offset, so the core writes checkpoints.

1. **Normal operation.**
   - Write a checkpoint at least every 256 KiB of raw output (a quarter of the holder's `TAIL_BYTES`, `holder.rs:17`). Recovery works only if the checkpoint offset is still inside the holder's tail, so the cadence is derived from that 1 MiB, not chosen freely. Skip checkpoints while the terminal is idle.
   - Also write one on **every PTY resize**, so the replayed bytes always run at the size that produced them (resizes are not in the byte stream).
   - Procedure: finish extraction; under the state lock capture the header and screen payload (`O(screen + pending_rows)`, not `O(history_mb)`); put a barrier in the writer queue; after the barrier has flushed every line up to `committed_next_seq`, write `ckpt.tmp` and rename it. A checkpoint therefore never refers to lines that are not on disk.
2. **Planned restart (`server.restart` / `Core::handover`).** `handover()` drains the writer, fsyncs, and writes a checkpoint header with `holder_raw_offset = saved_offset` next to the existing full snapshot `<state>/screens/<addr>.snap` (`runtime.rs:~286`). Adoption restores that snapshot as today, places the tracked ref `pending_rows` rows above the top of the active screen, and replays `tail[saved_offset - raw_offset..]`. The existing exact path stays exact: zero lines lost or duplicated.
3. **Unplanned crash.** Load `ckpt` and compare with the holder's tail start `h.raw_offset`:
   - `ckpt.holder_raw_offset >= h.raw_offset`: create the screen at `ckpt.cols × ckpt.rows`, write the payload into it, resize to the holder's current size, set the tracked ref from `pending_rows`, replay `tail[(ckpt.holder_raw_offset - h.raw_offset)..]`, and discard replies the replay generates (they were answered before the crash, as today). History has no gap and no duplicates. The existing `screen` field keeps reporting what was observed: `"inexact"`, because parser state such as a half-received escape sequence is not in the payload.
   - `ckpt.holder_raw_offset < h.raw_offset`: output outran the holder's tail. Replay the full tail into a new screen as today and flag the first line committed afterwards `GAP_BEFORE`.
   - No `ckpt` yet: treat as offset 0 with a blank screen at the terminal's initial size.
4. **Finished terminals.** On `record_finish`, flush the remaining active-screen lines so `terminal.history.*` keeps working on finished terminals (unlike `terminal.attach`, which rejects them). Delete `ckpt`; it is no longer needed.
5. **Cleanup.** Delete `<state>/history/<terminal_id>/` in `Core::remove()` (covers `terminal.rm`, `--rm` ephemeral runs and retention `prune()`). Add `"history"` to `CLONE_FORGETS` (`server.rs:161`) so cloned machine disks never inherit another machine's history.

### 3.5 Limits and Privacy

History keeps terminal output on disk beyond the life of the terminal, including any secret that gets printed. `docs/security.md` already warns that saved screens may contain secrets; this plan lengthens how long they exist, so it adds hard limits:

| Setting | Proposed default | Effect |
| --- | --- | --- |
| `history_disk_mb` (per terminal) | 256 | Oldest whole segments are evicted past this size; `0` turns history off for that terminal |
| `history_disk_total_mb` (all terminals) | 4096 | Past this size, the oldest segments of finished terminals go first, then of live ones |
| Writer queue | 8 MiB of encoded lines | On overflow or an I/O error (disk full, permission) the core never waits: lines that cannot be queued are dropped **without** a `seq`, the next committed line is flagged `GAP_BEFORE`, and `metrics.state` reports `"gap"` until writes succeed again |

`security.md` must describe the new directory, the limits, and that `terminal.rm` deletes the history.

---

## 4. Anchors, Exact Reflow Metrics, and Pagination API

### 4.1 Anchor Definition

**Never use wrapped visual row numbers as anchors.** Any width change triggers reflow and invalidates visual row indices. Anchors bind to immutable logical lines:

```json
{
  "seq": 482910,
  "sub_wrap": 0
}
```

- `seq: u64`: Monotonic logical line ID (hard newline boundary), immutable for the lifetime of the terminal (never reused after segment eviction).
- `sub_wrap: u32`: Zero-based wrapped row index within logical line `seq` under the caller's requested `cols`.

### 4.2 Wire Row Format: RLE Styled Spans + Semantic Color Table

Returning per-cell JSON arrays (`Vec<vt::Cell>`) has two critical flaws: (1) a 100-row × 140-column page expands to 1–3 MiB of JSON, causing scroll lag and saturating SSH/P2P links; (2) baking backend-resolved RGB values into cells breaks frontend theme switching and `minimum_contrast` adaptation (`crates/dogr-term/src/vt.rs`).

Instead, `terminal.history.fetch` returns **RLE styled spans** with per-response deduplicated `styles` and `links` tables:

```json
{
  "styles": [
    { "fg": "default", "bg": null, "flags": 0 },
    { "fg": { "ansi": 1 }, "bg": null, "flags": 1 },
    { "fg": { "rgb": [152, 195, 121] }, "bg": null, "flags": 0 }
  ],
  "links": [
    "https://example.com/issue/42"
  ],
  "rows": [
    {
      "seq": 482910,
      "sub_wrap": 0,
      "wrapped_next": true,
      "cells": 31,
      "runs": [
        { "text": "error", "s": 1 },
        { "text": ": failed to compile ", "s": 0 },
        { "text": "issue #42", "s": 2, "l": 0 }
      ]
    }
  ]
}
```

- Payload shrinks by **20–50×** compared to cell-by-cell JSON.
- Frontends resolve `default` / `ansi(0..255)` / `rgb` against their own active `Theme` (`palette16`, `minimum_contrast`), so light and dark windows viewing the same terminal render accurately and re-theme instantaneously.
- Runs map directly into `dogr-term`'s `vt::Cell` vectors and `paint.rs`'s `RunKey` batching.
- `cells` is the number of display cells the row uses, so a client can check its own width computation against the backend's.
- The 20–50× figure is against per-cell JSON. Against raw ANSI text the sizes are comparable. ANSI text, parsed by the client's own `libghostty-vt`, was considered as the wire format: it needs no new schema or decoder, but it loses style deduplication and needs a side array for each row's `(seq, sub_wrap)`. RLE stays for now; revisit it if the span decoder grows beyond a few hundred lines.

### 4.3 Core History Endpoints (`terminal.history.*`)

All history methods live under `terminal.*` to match `herdr-core`'s namespace, CLI generation, OpenRPC schema (`HC_UPDATE_SCHEMA=1 cargo test -p herdr-core --test m0`) and remote routing (`ON_A_TERMINAL`). Handlers and types go into new files (`api/history.rs`, `api/history_types.rs`), because `api.rs` (45.8 KB) is close to the 48 KB cap.

#### 1) `terminal.history.metrics` (Exact Scrollbar Region Calculation)

- **Request**: `{ "terminal", "cols": u16, "rows": u16 }`
- **Why naive `ceil(display_cols / cols)` fails**: a wide character (CJK/Emoji, width 2) cannot be split across a row boundary. Five CJK characters (`display_cols = 10`) at `cols = 5` wrap into **3 visual rows** (`你好_`, `啊世_`, `界`), not `ceil(10 / 5) = 2`. Over tens of thousands of lines the drift breaks scrollbar positioning and `around(visual_row)` jumps. The wrap rule is libghostty's: a wide character that does not fit in the last column moves to the next row and leaves that cell empty.
- **Exact computation from RAM** (no block pruning: the longest line in 1,024 lines almost always exceeds `cols`, so pruning rarely helps):
  1. **In-RAM index per terminal**: `display_cols: Vec<u32>` (4 B/line, about 4 MB per 1M lines), a `HAS_WIDE` bit per line, and for each wide line a cell-width bitmap (1 bit per display cell, about `display_cols / 8` bytes). It is built lazily from `.idx` and `.style` on the first metrics call after startup, extended on every commit, and bounded by the disk budget.
  2. **Line height at width `C`**: `display_cols <= C` is `1`; a line without wide cells is `ceil(display_cols / C)`; a wide line walks its bitmap with the rule above. Nothing is read from disk.
  3. **Per-`cols` cache**: block prefix sums (1,024 lines per block) for the 4–8 most recently used widths, extended incrementally on append. `total_visual_rows` is `O(1)` on a cache hit; `visual_row -> (seq, sub_wrap)` is a binary search over blocks plus a scan inside one block.
  4. **Cost targets**: first query at a new width on 1M mostly-ASCII lines in about 5 ms; on 1M CJK-heavy lines in about 150 ms; cached widths in about 1 ms. A window being dragged produces many new widths, so the pass runs on a blocking worker, never under the core lock, and is cancellable.
  5. **Must be tested differentially**: reflow random mixed-width lines with this algorithm and with a scratch libghostty `Terminal` at width `C`; row counts must be identical.
- **Response**: `{ "total_visual_rows": u64, "base_seq": u64, "live_start_seq": u64, "alt_screen": bool, "state": "ok" | "gap" | "disabled" }`. Rows with `seq >= live_start_seq` are volatile (section 3.1). `state` reports what was observed, not what is assumed.

#### 2) `terminal.history.fetch` (Anchor- or Row-Based Slice Fetch)

- **Request**:
  - `terminal`: terminal address (`t7`, name, or `machine/t7`)
  - `cols: u16`, `rows: u16`: the caller's viewport (applied per request)
  - `target`: one of:
    - `{ "before": anchor }`: older visual rows strictly before `anchor`
    - `{ "after": anchor }`: newer visual rows strictly after `anchor`
    - `{ "around": { "anchor": anchor } | { "visual_row": u64 } }`: rows centered on an anchor or a scrollbar coordinate
    - `{ "tail": true }`: the latest bottom visual rows
  - `limit: u32`: maximum visual rows (server-capped, e.g., 512)
- **Response**:
  - `styles`, `links`, `rows`: RLE styled visual rows (section 4.2)
  - `head_anchor`, `tail_anchor`: boundary anchors of the slice
  - `has_more_before: bool`, `has_more_after: bool`
  - `first_visual_row: u64`, `total_visual_rows: u64`, `live_start_seq: u64`
  - `clamped: bool`: an anchor below `base_seq` (evicted) is clamped to the oldest retained row instead of failing, and this flag is set so the client can show "older output was removed"

#### 3) `terminal.history.copy` (Cross-Page & Cross-Boundary Selection Copy)

- **Request**: `{ "terminal", "cols": u16, "start_anchor", "start_col": u16, "end_anchor", "end_col": u16 }`
- **Response**: `{ "text": String }`: plain text reconstructed across evicted frontend pages and across the disk/live-screen boundary, with soft wraps joined back into logical lines as in standard terminal copy.

---

## 5. Concurrency, Transport, Remote Routing, and Compatibility

### 5.1 Single-Threaded Runtime and Lock Discipline

`herdr-core` runs a single-threaded Tokio executor (`Builder::new_current_thread()` in `crates/herdr-core/src/server.rs:88`) with a global `Core::state` mutex. The PTY is read by the holder process (`holder.rs`); the core receives its bytes over the holder link and feeds the screen on that executor. History must not stall that path:

- **Extraction runs inside the same lock hold as feeding the screen, with bounded work**: at most one slice of `S` bytes (section 3.1) and the rows it scrolled off. It hands finished lines to the writer by a non-blocking channel send.
- **Never perform disk I/O, reflow, metrics passes or search while holding `core.lock()` or on the executor thread.** Under the lock, only clone `Arc<SegmentHandle>` values, take a snapshot of the small active-screen tail and the writer queue, drop the lock, then dispatch with `tokio::task::spawn_blocking`.
- **The writer is one dedicated thread per core** with the bounded queue and the overflow policy from section 3.5. The core never waits for it, and readers see its queue through a shared handle.

### 5.2 Streaming Transport and Cooperative Cancellation

- **Dedicated credit-controlled channels**: channel 0 carries JSON-RPC request/response traffic only (`MAX_CONTROL = 64 MiB` disconnects overflowed clients, `wire.rs:32`).
  - `terminal.history.search` opens a framed stream channel (like `events.subscribe`) delivering JSON lines with `CREDIT` flow control, or supports paged fetch by search id.
  - Incremental scroll-metric updates travel through `events.subscribe` (coalesced per terminal per tick) or an attach-stream control frame, not channel 0.
- **Cooperative cancellation reuses `Cancellation`** (`server.rs:20-35`, with its `watch` channel and `request_cancelled()`), not a second flag type. `Inflight::spawn` only knows two cases today: the `Pending::Abort` method allowlist (`machine.exec`, `terminal.put`, `terminal.wait`, ...) and `Cancellation::for_request` (`terminal.send`, `terminal.run --wait`). `AbortHandle::abort()` cannot interrupt a blocking disk loop, so `terminal.history.metrics`, `fetch` and `search` join the `Cooperative` case: `for_request` is generalized to them, and blocking workers poll the receiver at every chunk or block boundary.

### 5.3 Remote Machines (SSH / P2P) and Backwards Compatibility

- **Remote routing**: Add `terminal.history.metrics`, `terminal.history.fetch`, `terminal.history.copy`, `terminal.history.search`, and `terminal.claim_size` to `ON_A_TERMINAL` in `crates/herdr-core/src/remote/route.rs`.
- **Remote cancellation forwarding**: Forward `$/cancelRequest` across `remote::Line` hops for tracked in-flight remote calls so typing in a remote terminal's Find panel cancels disk scans on the remote host immediately.
- **Per-target capability negotiation**:
  - Advertise new capabilities in `FEATURES` (`crates/herdr-core/src/api.rs`), e.g., `"paged_history"`, `"disk_search"`, `"explicit_size_claim"`.
  - Keep `terminal.attach` 100% backwards-compatible by default for CLI `hc attach` and existing agents; enable non-preemptive / zero-scrollback attach behavior via opt-in `AttachParams` flags.
  - For remote terminals (`box/t7`), negotiate capabilities against the **target machine's** `hello.features` (just as `remote/viewers.rs` negotiates `size_control`), falling back gracefully to legacy local scrollback when connected to vanilla `herdr-core`.

---

## 6. Non-Preemptive `attach` and Multi-Frontend Sizing Policy

### 6.1 Hybrid Live Stream (`Follow`) and Unified History (`History`)

- `dogr-backend`'s live VT and history writer run continuously regardless of attached viewers; slow, disconnected or reconnecting viewers never alter or truncate history.
- **`Follow` mode (live bottom)**: `terminal.attach` keeps streaming raw PTY bytes so `dogr-term`'s local `libghostty-vt` preserves alternate screens, Kitty graphics, key/mouse encoders, IME cursor placement and `DEC 2026` synchronized output. When `paged_history` is negotiated, `dogr-desktop` attaches with `history: 0` and a minimal local scrollback.
  - **The local VT in Follow mode always has the PTY grid size, on the primary screen as well as the alternate screen.** Raw bytes contain relative cursor motion that is only correct at that size, so a 60-column window cannot run a 60-column VT on a 140-column PTY.
  - The controller shows the grid 1:1. A non-controller shows the controller's grid **scaled or horizontally panned, read-only for mouse coordinates**, with a one-click "Take control" that claims the size and snaps to 1:1.
- **`History` mode (scrolled up by at least one row)**: the viewer locks onto a `(seq, sub_wrap)` anchor and renders only from `terminal.history.fetch`, which already includes the live screen tail, so there is no duplicate or missing row across the live/disk seam. Here every viewer uses **its own `cols`** and the backend reflows.
- **The seam when `cols` differ.** Leaving Follow, the client takes the `(seq, sub_wrap)` of the top visible row and requests the same anchor at its own `cols`. The same logical line stays at the top even though the wrapping changes. Returning to the bottom resumes Follow.
- Not in v1: a server-rendered live tail at the viewer's own `cols` for non-controllers (section 10).

### 6.2 Decoupled Focus vs. Explicit Controller Preemption (`terminal.claim_size`)

1. **History viewing (zero preemption)**:
   - Every frontend passes its own `(cols, rows)` to `terminal.history.metrics` and `terminal.history.fetch`. Wide panes (140 cols), narrow splits (60 cols), and mobile views (45 cols) browse history concurrently without disturbing each other. This independence is for `History` mode only; `Follow` mode always shows the PTY grid (section 6.1).
2. **Decouple `wire::FOCUS` from size ownership**:
   - Keep sending `wire::FOCUS` frames so programs with `DEC 1004` enabled still receive `\x1b[I` / `\x1b[O`.
   - On the backend (`viewers.rs`), when a viewer attaches with explicit size control enabled, **neither `attach` (if a leader already exists), nor `viewer_focus`, nor non-leader `viewer_resize` steals leadership**.
   - On the frontend (`attached_io.rs`, `view.rs`), stop claiming size in `on_focus(true, true)` (`OnFocus::Claim`) and stop calling `take_size()` on bare mouse clicks/selection drags.
3. **Explicit preemption trigger (`terminal.claim_size`)**:
   - A viewer preempts PTY ownership **only on deliberate interactive intent**: typing keyboard input (excluding copy/find/scroll shortcuts), clicking an explicit "Take Control" banner/button, or invoking a dedicated shortcut.
   - Preempting updates the OS PTY `(cols, rows)` and binds `Display` facts (`fg`/`bg`/`cursor`/`cell`) and OSC 10/11/12 / mode 2031/2048 query ownership to the new controller. If the controller detaches, `Display` ownership reassigns cleanly without resizing the PTY until another viewer claims it.
4. **Graceful non-controller full-screen adaptation**:
   - While another viewer owns the PTY size, non-controlling viewers in `Follow` mode render the controller's grid (primary and alternate screen alike) using **proportional scaling or horizontal panning in read-only observation mode** (preventing distorted mouse-coordinate clicks) with a clear one-click action to claim control and snap to 1:1.
   - **Pitfall to avoid**: Never set the OS PTY to an artificially huge width (e.g., 512 cols) hoping clients can rewrap live output—CLI tools (`cargo`, progress bars, `ls`, `readline`) depend on `TIOCSWINSZ` for cursor math and progress bar layout.

---

## 7. Disk Search Behavior Details (`terminal.history.search`)

1. **Live-First Reverse Chunked Scan**:
   - Search starts from the **newest live active-screen lines** first, then scans `seg_*.text` segments backwards in chunks (e.g., 256 KiB per chunk) on a `spawn_blocking` worker. Fresh bottom errors appear immediately, and older matches stream in progressively. Matches inside the live region have volatile anchors (section 3.1).
2. **Exact Match Coordinates for Wrapped Jumping**:
   - Each match carries `{ "seq": u64, "byte_start": u32, "byte_end": u32, "preview": String }` (plus optional `visual_row: u64` when `cols` is supplied).
   - Clicking a match on a long wrapped logical line lets the backend compute the **exact `sub_wrap`** containing `byte_start..byte_end` under the caller's `cols`, and lets the frontend render exact `SearchSpan` highlights on visible rows without client-side re-matching.
3. **Bounded Preview Streaming**:
   - To prevent high-frequency queries (e.g., `"e"` matching 50,000 lines) from exhausting memory or clogging the socket, the search stream emits incremental total counts (`FindLabel::Searching(total)`) plus a bounded preview window holding the newest matches (e.g., 200); scrolling deeper into the match list fetches additional preview pages by search cursor/offset.
4. **Immediate Cooperative Cancellation**:
   - Every keystroke cancels the previous search via `$/cancelRequest` (cancelling the worker through `Cancellation` and forwarding across remote hops) so stale disk I/O stops within one chunk read.

---

## 8. `dogr-desktop` Interface Contract

Frontend changes are implemented and tracked in the `dogr-desktop` repository; this section only fixes the contract with the backend. Facts about `dogr-desktop` that this plan relies on, as of this revision: `HISTORY_LINES = 2000` and `on_focus(true, true) => OnFocus::Claim` in `dogr-app/src/attached_io.rs`; `take_size()` on click in `dogr-term/src/view.rs`; scrollbar math in `f32` in `dogr-term/src/scrollbar.rs`; local search through `ghostty_search_*` behind `dogr-app/src/find.rs`.

| Frontend area | Backend guarantees | Frontend must |
| --- | --- | --- |
| **Capabilities**<br>`dogr-shell`, `dogr-hc` | `hello.features` advertises `paged_history`, `disk_search`, `explicit_size_claim`, evaluated against the **target** machine (as `size_control` is today) | Add the matching `Capability` values and typed methods (`history_metrics`, `history_fetch`, `history_copy`, `history_search`, `claim_size`); decode RLE rows; wire credit-controlled search streams, `$/cancelRequest` and metric updates; fall back to local scrollback against vanilla `herdr-core` |
| **Attach and focus**<br>`dogr-app` (`attached_io.rs`, `pump.rs`) | Negotiated viewers never gain the size by focus, click, scroll or non-leader resize (section 6.2) | Send `history: 0` when `paged_history` is negotiated; make focus forward `DEC 1004` only (`OnFocus::Tell`); drop the implicit `take_size()` on click; call `claim_size` only on typing or the explicit "Take control" action |
| **Term view**<br>`dogr-term` (`view.rs`, `vt.rs`, `paint.rs`) | Rows carry semantic colors (`Default` / `Ansi` / `Rgb`), links, `seq`, `sub_wrap` and `cells` (display cells used) | Reuse `paint.rs`; add a theme-aware span decoder (`palette16`, `minimum_contrast`); `Follow` renders the local VT, `History` renders fetched slices with blank placeholders on uncached ranges and debounced (~30–50 ms), cancelled fetches; anchor selection plus `terminal.history.copy`; link detection (`links.rs`) over fetched rows |
| **Scrollbar**<br>`dogr-term/src/scrollbar.rs` | `u64` visual-row totals from `metrics` | Do the thumb/row math in `f64`, keeping coordinates `u64` (`f32` loses precision above about 16M rows) |
| **Find panel**<br>`dogr-app` (`find.rs`, `ui/find_area.rs`) | Matches carry `{ seq, byte_start, byte_end, preview }` plus `visual_row` when `cols` is given; a stream or cursor pages through them | Extend `SearchLine` with `anchor`, `byte_start`, `byte_end`, `visual_row: u64`; route `find_set` / `find_step` to the cancellable search; reuse `find::snippet` and `find::window`; clicking a match fetches `around` the exact anchor |

Kitty graphics keep working on the live screen; archiving them inside scrolled-off history is out of scope for v1.

---

## 9. Phased Implementation Plan

Each phase starts with the tests in its last column (the repository is test-first) and ends with `just check` passing. Every phase is a separate pull request to `master`.

| Phase | Deliverables | Tests written first |
| --- | --- | --- |
| **0. Sizing fixes** (independent, upstreamable) | `size_control` viewers keep the size on `attach` (when a leader exists), `viewer_focus` and non-leader `viewer_resize`; `terminal.claim_size`; `explicit_size_claim` in `FEATURES`; `dogr-term` scrollbar in `f64` | Focus and click from a non-leader leave the PTY size alone; typing by a non-leader claims it; `DEC 1004` is still forwarded; legacy attach (no `size_control`) behaves exactly as before |
| **1a. Extraction & storage** | `ghostty-vt` wrapper: tracked ref and cell/style/hyperlink/width readers (upstreamable); extractor with rules (a)–(e); writer thread with queue policy; `.idx` / `.text` / `.style`; unified view; `terminal.read lines=N` over it; handover flush; `Core::remove` and `CLONE_FORGETS` cleanup | A wrapped line is not committed until complete; 8 KiB of `\n` in one chunk leaves no gap; `RIS` and `CSI 3J` set flags and never rewrite disk; cursor-up rewrites inside the viewport are not committed; handover loses and duplicates 0 lines; memory stays flat under a 100 MB burst; disk-full drops lines with `GAP_BEFORE` and never blocks the PTY |
| **1b. Checkpoints & limits** | `ckpt` (cadence, on resize), crash recovery, rotation, per-terminal and global eviction, fsync policy, deferred unlink on Windows, `history_disk_mb` / `history_disk_total_mb`, `security.md` update | `kill -9` of the core at random points: no gap and no duplicate when the checkpoint is inside the holder tail, `GAP_BEFORE` otherwise; torn `.idx` tail is truncated; eviction during an open read works on Windows; measured checkpoint size and write amplification |
| **2a. Fetch & copy** | `terminal.history.fetch` (`before`, `after`, `around` anchor, `tail`) with RLE rows and `clamped`; `terminal.history.copy`; `remote/route.rs`; schema regeneration | Seams between disk, queue and live screen show each row once; anchors survive eviction; remote fallback against a vanilla peer; finished-terminal reads |
| **2b. Metrics** | In-RAM index; `terminal.history.metrics`; `around` by `visual_row` | Differential reflow test against libghostty at odd `cols` on mixed CJK/Emoji; the cost targets from section 4.3 on 1M-line corpora (ASCII and CJK-heavy) |
| **3. Search** | `terminal.history.search` over the live screen and reverse `seg_*.text` on blocking workers, cooperative cancellation, remote `$/cancelRequest` forwarding, exact `{seq, byte_start, byte_end}`, bounded previews | No ANSI in results; fresh bottom lines are found at once; first hit in under a second on 100 MB; high-frequency queries stay memory-bounded; typing cancels within one chunk |
| **4. `dogr-desktop`** | Contract from section 8 implemented in the `dogr-desktop` repository | Smooth blank-to-populated scrollbar drag; no flicker one row above the bottom; a theme switch recolors history; non-controller scale/pan and explicit claim |

**Repository rules checklist** (`AGENTS.md`):

- New code goes into new files (`history/`, `api/history.rs`); `api.rs` (45.8 KB), `api/types.rs` (34.9 KB) and `server.rs` (34.1 KB) get no more than small hooks.
- Regenerate the schema (`HC_UPDATE_SCHEMA=1`), run `just notices` for any new dependency, update `crates/herdr-core/src/SKILL.md` and `CHANGELOG.md`.
- The focus change alters documented behavior for negotiated clients, so it needs the maintainer's agreement before it merges upstream.
- Phase 0 and the `ghostty-vt` wrapper changes are written to be upstreamable. Only history storage stays fork-only. This keeps the fork's footprint in shared files (`server.rs`, `viewers.rs`, `runtime.rs`, `runtime/holders.rs`, `api.rs`, `remote/route.rs`) as small as possible when merging upstream.

---

## 10. Open Questions and Non-Goals

**Open questions**

| # | Question | Needed before |
| --- | --- | --- |
| 1 | Non-controller Follow mode: show the controller's grid scaled or panned (current plan), or push a server-rendered live tail at the viewer's own `cols`? The second removes the seam jump but adds a streaming API | Phase 4 |
| 2 | Search semantics: literal or regex, case rules, Unicode normalization. They must match the frontend's local `ghostty_search_*` behavior | Phase 3 |
| 3 | Checkpoint cost: is `paint_with_reflow(pending_rows, true)` small enough at a 256 KiB cadence for 50 busy terminals? If not, lengthen the holder tail or lower the cadence | Phase 1b |
| 4 | Defaults for `history_disk_mb` / `history_disk_total_mb`, and whether history is on by default for plain `hc` users | Phase 1b |
| 5 | Should legacy `hc attach history:N` read beyond the in-memory scrollback through the unified view? | Phase 2a |
| 6 | Store OSC 133 prompt marks as line flags for jump-to-prompt? | after v1 |

**Non-goals**: persisting alternate-screen content; archiving Kitty graphics in history; byte-exact replay of old output; syncing history between machines; protection against disk tampering or bit rot.
