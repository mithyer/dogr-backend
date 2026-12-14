# dogr-backend Architecture and Migration Plan

> Status: Revised design proposal (based on the `mithyer/herdr-core` fork, targeting `dogr-desktop` and multi-frontend workflows)

This document specifies the architectural transition from `herdr-core` to `dogr-backend`, covering storage and VT extraction, rotating segmented persistence and crash recovery, exact wide-character reflow metrics, anchor-based pagination with RLE styled encoding, decoupled multi-viewer sizing, remote/concurrency boundaries, disk-backed search, and `dogr-desktop` integration.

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
2. **Exact per-viewer reflow and scroll metrics**: `dogr-backend` computes exact wrapped visual row counts (including CJK/Emoji wide characters) for each viewer's `cols` without reading line payloads unnecessarily.
3. **Anchor-based pagination with theme-preserving RLE spans**: History slices return immutable logical anchors and run-length-encoded (RLE) styled spans with semantic colors so payloads stay compact and frontends keep independent themes.
4. **Seamless live/history boundary**: `terminal.attach` remains non-preemptive and raw-byte-compatible for live viewing, while all `terminal.history.*` queries present one unified view over immutable disk segments plus the live active screen.
5. **Decoupled focus and explicit PTY controller preemption**: Focusing, scrolling, or selecting text never steals PTY dimensions (while preserving `DEC 1004` focus reporting); interactive control is claimed explicitly via `terminal.claim_size`.
6. **Virtualized async rendering and disk search**: Dragging into uncached ranges paints blank placeholders immediately, debounces/cancels stale fetches, and searches both live output and disk plain text backwards with drift-free jumping.
7. **Fork isolation and backwards compatibility**: New capabilities live in an isolated `crates/herdr-core/src/history/` module, follow `herdr-core`'s `terminal.*` RPC conventions, forward cleanly across remote SSH/P2P hops, and stay opt-in behind `hello.features` so CLI `hc attach` and vanilla `herdr-core` peers continue working unchanged.

---

## 2. Overall Architecture and Responsibility Split

```text
  [Child Process] ──▶ [OS PTY] ──▶ [holder process (retained for process survival)]
                                        │ raw PTY bytes (TURN = 8 KiB)
                                        ▼
                       ┌───────────────────────────────────────────────────────────┐
                       │                 dogr-backend (core fork)                  │
                       │                                                           │
                       │  1. Live VT Parser (libghostty-vt, active viewport live)  │
                       │     └─ GhosttyTrackedGridRef extracts scrolled-off lines  │
                       │  2. Segmented History Engine (crates/herdr-core/src/history/)
                       │     ├─ manifest.json   seq range + holder_raw_offset ckpt │
                       │     ├─ seg_NNNNNN.styled  RLE styled logical lines        │
                       │     ├─ seg_NNNNNN.idx     Fixed-width index (commit log)  │
                       │     └─ seg_NNNNNN.plain   Sanitized UTF-8 for search      │
                       │  3. Unified View = [Disk Segments] + [Live Active Screen] │
                       │  4. RPC & Framed Stream API (terminal.* namespace)        │
                       │     ├─ terminal.attach           Raw live stream (Follow) │
                       │     ├─ terminal.history.metrics  Exact total_visual_rows  │
                       │     ├─ terminal.history.fetch    RLE styled page slices   │
                       │     ├─ terminal.history.copy     Cross-page/live copy     │
                       │     ├─ terminal.history.search   Cancellable stream search│
                       │     └─ terminal.claim_size       Explicit PTY controller  │
                       └────────────┬─────────────────────────────┬────────────────┘
                                    │ (per-viewer reflow & RLE)   │ (streamed matches)
           ┌────────────────────────┼─────────────────────────────┼────────────────────┐
           ▼                        ▼                             ▼                    ▼
  [dogr-desktop main]     [dogr-desktop float/split]      [Other clients]       [CLI / Agents]
  (cols = 140)            (cols = 60)                     (cols = 45)           (legacy attach)
    ├─ Follow mode: raw stream ─▶ local libghostty-vt active screen (0-line local scrollback)
    ├─ History mode: scrollbar (f64) ─▶ placeholder ─▶ debounced fetch ─▶ theme-mapped vt::Frame
    └─ Find panel: bounded preview list ─▶ click {seq, byte_range} ─▶ jump to exact sub_wrap
```

### Component Ownership Table

| Capability | Owner | Responsibilities |
| --- | --- | --- |
| **PTY ownership & crash isolation** | `holder` (reused) | Retain the dual-process `crates/herdr-core/src/holder.rs` model so child programs survive backend restarts and upgrades |
| **VT extraction & segmented persistence** | **`dogr-backend`** (`src/history/`) | Keep active viewport mutable in `libghostty-vt`; extract logical lines once scrolled off into scrollback via `GhosttyTrackedGridRef`; flush rotating segments asynchronously on a dedicated writer thread |
| **Unified anchor & pagination API** | **`dogr-backend`** | Serve `before`, `after`, and `around` slices seamlessly across disk segments and the live active screen; encode styled spans with semantic color palettes |
| **Exact scroll metrics** | **`dogr-backend`** (compute)<br>**`dogr-desktop`** (draw) | Backend maintains block summaries (`max_display_cols`) and per-`cols` LRU exact prefix sums; frontend `scrollbar.rs` maps `u64` rows to thumb geometry in `f64` |
| **Multi-viewer sizing & preemption** | **`dogr-backend`** (arbitrate & reflow)<br>**`dogr-desktop`** (adapt & claim) | Decouple `FOCUS` (`DEC 1004`) from size ownership; preempt PTY size only on explicit `terminal.claim_size`; render non-controlling full-screen views read-only with scale/pan |
| **Virtualized viewport & async painting** | **`dogr-desktop`** (`dogr-term`) | Render live active screen in `Follow` mode; maintain sparse anchor-indexed page cache, blank placeholders, anchor selection, and link detection in `History` mode |
| **Disk search, previews & jumping** | **`dogr-backend`** (search)<br>**`dogr-desktop`** (UI) | Search live active screen + `seg_*.plain` backwards on blocking workers with cooperative cancellation; stream bounded previews + exact `{seq, byte_start, byte_end}` coordinates |

---

## 3. Persistent Storage, VT Extraction, and Crash Recovery (`dogr-backend`)

### 3.1 Primary vs. Alternate Screen Separation and Mutable Viewport Semantics

Primary-screen terminal output is **not** append-only at `\n` boundaries: inline TUIs (`cargo`, `docker compose`, coding agents, multi-line `readline` prompts) routinely move the cursor upward (`CSI n A`), erase lines (`CSI 2K`/`CSI J`), or use scroll regions (`DECSTBM`) to rewrite multiple rows inside the active viewport. Flushing lines upon `\n` would pollute disk history with transient redraws.

Additionally, `libghostty-vt` (`vendor/ghostty/include/ghostty/vt/terminal.h`) does not provide a row-eviction callback. Therefore, extraction works as follows:

1. **Mutable active viewport in memory**:
   - The live `libghostty-vt` instance owns the current active screen (`rows` lines) as the mutable tail.
   - Disable `GHOSTTY_TERMINAL_OPT_RESIZE_PULL_SCROLLBACK` so resizing a terminal taller never pulls already-flushed scrollback rows back into the mutable active screen.
2. **Scroll-off extraction via `GhosttyTrackedGridRef`**:
   - Maintain a `GhosttyTrackedGridRef` cursor (`vendor/ghostty/include/ghostty/vt/grid_ref_tracked.h`) anchored to the last primary-screen row already exported to the history engine. (A tracked grid reference stays bound to the primary screen's page list even while the alternate screen is active.)
   - After feeding PTY bytes to `libghostty-vt`, inspect primary scrollback rows strictly between the tracked cursor and the top of the active screen.
   - Join soft-wrapped physical rows using `GHOSTTY_ROW_DATA_WRAP` and `GHOSTTY_ROW_DATA_WRAP_CONTINUATION` into complete logical lines, reading cell text/graphemes, styles, wide flags, and OSC 8 hyperlink URIs via `ghostty_grid_ref_*`, then advance the tracked cursor and send the finalized logical-line batch to the async disk writer.
   - `CSI 3J` (clear scrollback) or `RIS` (`\x1bc`) does **not** rewrite immutable disk history; instead, it emits a `CLEAR_BOUNDARY` marker record in the index (or optional logical start offset if a viewer requests "since clear").
3. **Alternate Screen (e.g., `vim`, `claude`, `htop`)**:
   - Alternate-screen redraws never enter persistent scrollback or the plain-text search index. Only live state and entry/exit boundaries (`ALT_EXIT` flag) are tracked.
   - Wheel events inside a live alternate screen continue routing to the application.
4. **Unified Read View**:
   - Every `terminal.history.*` call (`metrics`, `fetch`, `copy`, `search`) reads over the logical concatenation **`[committed disk segments] + [in-memory unflushed writer queue] + [current primary active screen snapshot]`**.
   - Active-screen lines receive virtual monotonic `seq` values starting at `committed_next_seq`, so newly printed bottom lines are immediately searchable, copyable across the live/history boundary, and seamlessly fetchable when scrolling up even 1 row.

### 3.2 Rotating Segmented Three-File Layout

Under `<state>/history/<terminal_id>/` (created with Unix mode `0700` / file mode `0600`, consistent with `docs/security.md`), each terminal stores **rotating numbered segments** (e.g., rotated every 16–32 MiB of `.styled` data) plus a small checkpoint manifest:

| File | Format | Purpose |
| --- | --- | --- |
| **`manifest.json`** | Atomically replaced metadata: `segments: [{ id, start_seq, end_seq, bytes }]`, `base_seq: u64`, `last_seq: u64`, `holder_raw_offset: u64` | Maps any `seq` to its segment via binary search over a tiny array (dozens of entries); records the exact holder byte offset checkpoint for restart/crash recovery |
| **`seg_<id>.styled`** | Append-only binary RLE logical-line records: UTF-8 text spans, semantic color/attribute runs (`Default` / `Ansi(0..255)` / `Rgb(r,g,b)`), OSC 8 hyperlink URIs, wide-char cell width metadata | `O(1)` random-access reads by byte offset; server-side reflow into viewer-width RLE rows while preserving client-side theme colors and contrast rules |
| **`seg_<id>.idx`** | Fixed-width little-endian record per logical line (38 bytes, padded to 40 bytes):<br>• `seq: u64` (monotonic, never reused)<br>• `seg_offset: u64`, `seg_len: u32`<br>• `plain_offset: u64`, `plain_len: u32`<br>• `display_cols: u32` (unwrapped display width in cells)<br>• `flags: u16` (`HAS_WIDE`, `EMPTY`, `ALT_EXIT`, `CLEAR_BOUNDARY`, `GAP_BEFORE`) | 1) `O(1)` lookup by `(seq - segment.start_seq) * RECORD_SIZE`;<br>2) Commit log for crash consistency;<br>3) Drives block summaries and fast wrap-height calculation without touching `.styled` or `.plain` |
| **`seg_<id>.plain`** | Sanitized UTF-8 logical lines with ANSI escapes and `\r` overwrite noise stripped (`\n`-delimited, matching `plain_offset`/`plain_len`) | Fast reverse chunked disk search and immediate snippet extraction |

#### Crash Consistency and Cross-Platform Segment Eviction

- **Strict write ordering (commit protocol)**: For every flushed batch, the background writer appends to `seg_<id>.styled` and `seg_<id>.plain` first, then appends the corresponding complete records to `seg_<id>.idx` **last**, and periodically updates `manifest.json` atomically.
- **Recovery on startup**: For the newest segment, validate `seg_<id>.idx` length to a multiple of `RECORD_SIZE` (dropping any partial trailing record), read the last valid record's `(seg_offset + seg_len)` and `(plain_offset + plain_len)`, and truncate any uncommitted tail bytes from `.styled` and `.plain`.
- **Cross-platform front eviction (Windows-safe)**: When a terminal exceeds its disk budget (`max_history_disk_mb`), evict the oldest whole segment(s) from the manifest while keeping `seq` monotonic. Readers hold reference-counted segment handles (`Arc<SegmentHandle>`); actual file unlinking happens only after the last reader drops the handle (abstracted behind `platform/`), avoiding Windows `ERROR_SHARING_VIOLATION` when eviction overlaps with an active search or fetch.

### 3.3 Lifecycle, Handover, Crash Recovery, and Cleanup

1. **Planned restart (`server.restart` / `Core::handover`)**:
   - Before writing final active-screen snapshots in `crates/herdr-core/src/runtime.rs`, `handover()` drains and flushes the history writer thread (analogous to `RegistryWriter::flush`) and persists `manifest.json` with `(last_seq, holder_raw_offset)` synchronized with `holder`'s `saved_offset`. On adoption, the next core restores `<state>/screens/<addr>.snap`, anchors `GhosttyTrackedGridRef` at the active screen boundary (everything older is already on disk), and replays only `tail[saved_offset - raw_offset..]`, losing or duplicating zero lines.
2. **Unplanned crash recovery**:
   - Without a clean handover snapshot (`crates/herdr-core/src/runtime/holders.rs`), compare `holder`'s tail start `h.raw_offset` against `manifest.holder_raw_offset` (the stream offset at the last committed disk flush):
     - If `manifest.holder_raw_offset >= h.raw_offset`, replay `tail[(manifest.holder_raw_offset - h.raw_offset).min(tail.len())..]` to rebuild the unpersisted active viewport.
     - If `h.raw_offset > manifest.holder_raw_offset` (output during the crash exceeded `holder`'s 1 MiB tail), replay the full 1 MiB tail and set `flags |= GAP_BEFORE` on the first recovered line so clients surface the discontinuity instead of silently misaligning history.
3. **Finished terminals and cleanup hooks**:
   - When a terminal finishes (`record_finish`), flush its remaining active screen lines to disk history so `terminal.history.*` continues working on finished terminals (unlike `terminal.attach`, which rejects finished terminals).
   - Remove `<state>/history/<terminal_id>/` inside `Core::remove()` (covering `terminal.rm`, `--rm` ephemeral runs, and retention `prune()`).
   - Add `"history"` to `CLONE_FORGETS` in `crates/herdr-core/src/server.rs` so cloned machine disks never inherit another machine's terminal history.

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

### 4.3 Core History Endpoints (`terminal.history.*`)

All history methods live under `terminal.*` to match `herdr-core`'s existing namespace, CLI generation, OpenRPC schema (`HC_UPDATE_SCHEMA=1 cargo test -p herdr-core --test m0`), and remote routing (`ON_A_TERMINAL`).

#### 1) `terminal.history.metrics` (Exact Scrollbar Region Calculation)

- **Request**: `{ "terminal", "cols": u16, "rows": u16 }`
- **Why naive `ceil(display_cols / cols)` fails**:
  - Wide characters (CJK/Emoji, width 2) cannot be split across a row boundary. Example: 5 CJK characters (`display_cols = 10`) at `cols = 5` wrap into **3 visual rows** (`你好_`, `啊世_`, `界`), whereas `ceil(10 / 5) = 2`. Over tens of thousands of lines, drift breaks scrollbar positioning and `around(visual_row)` jumps.
  - Furthermore, $\sum \lceil d_i / C \rceil$ is non-linear in $C$, so a single `cols`-independent prefix sum cannot answer arbitrary widths.
- **Exact, fast computation**:
  1. **Block-level pruning**: Maintain an in-memory block summary per 1,024 logical lines storing `(line_count, max_display_cols)`. Whenever `max_display_cols <= cols`, every character sum in every line fits within a single row (guaranteed even with wide characters!), so the entire 1,024-line block has exact height `line_count` and is skipped in **`O(1)`**.
  2. **Selective exact wrapping**: Inside blocks where `max_display_cols > cols`, lines with `display_cols <= cols` have height `1`; narrow-only lines (`flags & HAS_WIDE == 0`) have exact height `ceil(display_cols / cols)`; only the subset of lines with `display_cols > cols && HAS_WIDE` compute exact wide-cell wrap height from their cell width runs.
  3. **Per-`cols` LRU prefix-sum cache**: Cache block prefix sums for the most recent 4–8 distinct viewer widths (updated incrementally on new line appends). Both `total_visual_rows` and `visual_row -> (seq, sub_wrap)` resolution run in **`O(log N)`** with zero drift.
- **Response**: `{ "total_visual_rows": u64, "base_seq": u64, "live_tail_seq": u64, "alt_screen": bool }`.

#### 2) `terminal.history.fetch` (Anchor- or Row-Based Slice Fetch)

- **Request**:
  - `terminal`: Terminal address (`t7`, name, or `machine/t7`)
  - `cols: u16`, `rows: u16`: Caller's viewport dimensions (applied independently per request)
  - `target`: One of:
    - `{ "before": anchor }`: Fetch older visual rows strictly before `anchor`
    - `{ "after": anchor }`: Fetch newer visual rows strictly after `anchor`
    - `{ "around": { "anchor": anchor } | { "visual_row": u64 } }`: Fetch rows centered on an anchor or scrollbar coordinate
    - `{ "tail": true }`: Fetch the latest bottom visual rows
  - `limit: u32`: Maximum visual rows to return (server-capped, e.g., 512)
- **Response**:
  - `styles`, `links`, `rows`: RLE styled visual rows (Section 4.2)
  - `head_anchor`, `tail_anchor`: Boundary anchors of the returned slice
  - `has_more_before: bool`, `has_more_after: bool`
  - `first_visual_row: u64`, `total_visual_rows: u64`, `live_tail_seq: u64`

#### 3) `terminal.history.copy` (Cross-Page & Cross-Boundary Selection Copy)

- **Request**: `{ "terminal", "cols": u16, "start_anchor", "start_col": u16, "end_anchor", "end_col": u16 }`
- **Response**: `{ "text": String }` — plain text reconstructed across evicted frontend pages and seamlessly spanning the disk/live-active-screen boundary (with soft wraps unwrapped back to logical lines, matching standard terminal copy semantics).

---

## 5. Concurrency, Transport, Remote Routing, and Compatibility

### 5.1 Single-Threaded Runtime and Lock Discipline

`herdr-core` runs a single-threaded Tokio executor (`Builder::new_current_thread()` in `crates/herdr-core/src/server.rs`) with a global `Core::state` mutex. To prevent history queries from stalling live PTY relays or typing:

- **Never perform disk I/O, reflow, or search while holding `core.lock()` or on the Tokio executor thread.**
- Under `core.lock()`, only clone immutable segment manifest handles (`Arc<SegmentHandle>`) and take a fast snapshot of the small active viewport tail, then immediately drop the lock and dispatch work via `tokio::task::spawn_blocking`.
- Disk writes run on a dedicated bounded-channel background writer thread per core (with backpressure-safe coalescing/spilling so PTY `pump` threads never block on `fsync`/disk stalls).

### 5.2 Streaming Transport and Cooperative Cancellation

- **Dedicated credit-controlled channels**: Channel 0 carries JSON-RPC request/response traffic only (`MAX_CONTROL = 64 MiB` disconnects overflowed clients in `crates/herdr-core/src/wire.rs`).
  - `terminal.history.search` opens a framed stream channel (like `events.subscribe`) delivering JSON lines with `CREDIT` flow control, or supports paged fetch-by-search-id.
  - Incremental `scroll_metrics` updates are delivered either via `events.subscribe` (coalesced per terminal/tick) or an attach-stream control frame, rather than flooding channel 0.
- **Cooperative cancellation**:
  - `Inflight::spawn` in `crates/herdr-core/src/server.rs` currently tracks only an explicit method allowlist for `$/cancelRequest`. Extend it to track `terminal.history.search` and `terminal.history.fetch`.
  - Pass a shared `Arc<AtomicBool>` cancellation flag into `spawn_blocking` workers (because `tokio::task::AbortHandle::abort()` cannot interrupt blocking disk loops); check it on every chunk/block boundary.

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

- `dogr-backend`'s live VT parser and segment writer run continuously regardless of attached viewers; slow, disconnected, or reconnecting viewers never alter or truncate backend history.
- **`Follow` mode (live bottom)**: `terminal.attach` continues streaming raw PTY bytes on its framed channel so `dogr-term`'s local `libghostty-vt` preserves full-fidelity alternate screens, Kitty graphics, key/mouse encoders, IME cursor placement, and `DEC 2026` synchronized output. When `paged_history` is negotiated, `dogr-desktop` requests `history: 0` on attach and configures its local `libghostty-vt` with zero/minimal scrollback (active viewport only).
- **`History` mode (scrolled up by ≥ 1 row)**: As soon as the user scrolls upward off the bottom, `dogr-term` locks onto a backend `(seq, sub_wrap)` anchor and renders exclusively from `terminal.history.fetch` (which already includes the live active screen tail). This eliminates any duplicate/missing-row flicker across the live-to-disk seam. Returning to the bottom seamlessly resumes `Follow` mode.

### 6.2 Decoupled Focus vs. Explicit Controller Preemption (`terminal.claim_size`)

1. **Primary history viewing (zero preemption)**:
   - Every frontend passes its own `(cols, rows)` to `terminal.history.metrics` and `terminal.history.fetch`. Wide panes (140 cols), narrow splits (60 cols), and mobile views (45 cols) browse concurrently without disturbing each other.
2. **Decouple `wire::FOCUS` from size ownership**:
   - Keep sending `wire::FOCUS` frames so programs with `DEC 1004` enabled still receive `\x1b[I` / `\x1b[O`.
   - On the backend (`viewers.rs`), when a viewer attaches with explicit size control enabled, **neither `attach` (if a leader already exists), nor `viewer_focus`, nor non-leader `viewer_resize` steals leadership**.
   - On the frontend (`attached_io.rs`, `view.rs`), stop claiming size in `on_focus(true, true)` (`OnFocus::Claim`) and stop calling `take_size()` on bare mouse clicks/selection drags.
3. **Explicit preemption trigger (`terminal.claim_size`)**:
   - A viewer preempts PTY ownership **only on deliberate interactive intent**: typing keyboard input (excluding copy/find/scroll shortcuts), clicking an explicit "Take Control" banner/button, or invoking a dedicated shortcut.
   - Preempting updates the OS PTY `(cols, rows)` and binds `Display` facts (`fg`/`bg`/`cursor`/`cell`) and OSC 10/11/12 / mode 2031/2048 query ownership to the new controller. If the controller detaches, `Display` ownership reassigns cleanly without resizing the PTY until another viewer claims it.
4. **Graceful non-controller full-screen adaptation**:
   - While another viewer owns the PTY size (especially inside an alternate-screen TUI), non-controlling viewers render the controller's grid using **proportional scaling or horizontal panning in read-only observation mode** (preventing distorted mouse-coordinate clicks) with a clear one-click action to claim control and snap to 1:1.
   - **Pitfall to avoid**: Never set the OS PTY to an artificially huge width (e.g., 512 cols) hoping clients can rewrap live output—CLI tools (`cargo`, progress bars, `ls`, `readline`) depend on `TIOCSWINSZ` for cursor math and progress bar layout.

---

## 7. Disk Search Behavior Details (`terminal.history.search`)

1. **Live-First Reverse Chunked Scan**:
   - Search starts from the **newest live active-screen lines** first, then scans `seg_*.plain` segments backwards in chunks (e.g., 256 KiB per chunk) on a `spawn_blocking` worker. Fresh bottom errors appear immediately, and older matches stream in progressively.
2. **Exact Match Coordinates for Wrapped Jumping**:
   - Each match carries `{ "seq": u64, "byte_start": u32, "byte_end": u32, "preview": String }` (plus optional `visual_row: u64` when `cols` is supplied).
   - Clicking a match on a long wrapped logical line lets the backend compute the **exact `sub_wrap`** containing `byte_start..byte_end` under the caller's `cols`, and lets the frontend render exact `SearchSpan` highlights on visible rows without client-side re-matching.
3. **Bounded Preview Streaming**:
   - To prevent high-frequency queries (e.g., `"e"` matching 50,000 lines) from exhausting memory or clogging the socket, the search stream emits incremental total counts (`FindLabel::Searching(total)`) plus a bounded newest preview window (e.g., first 200 matches); scrolling deeper into the match list fetches additional preview pages by search cursor/offset.
4. **Immediate Cooperative Cancellation**:
   - Every keystroke cancels the previous search via `$/cancelRequest` (setting the worker's `Arc<AtomicBool>` and forwarding across remote hops) so stale disk I/O stops within one chunk read.

---

## 8. `dogr-desktop` Integration Mapping

Based on `/Users/ray/Documents/wiki/herdogr-v2/dogr-desktop`, the existing layered crates map cleanly:

| `dogr-desktop` Crate / File | Current State | Required Changes |
| --- | --- | --- |
| **`dogr-shell`**<br>`dogr-shell/src/live.rs`<br>`dogr-shell/src/herdr/attachment.rs` | Defines `Live`, `Terminals`, `Capability`, `StreamItem`; `HerdrLive::attach` sends `history: options.history_lines` | • Add capabilities: `PagedHistory`, `BackendScrollMetrics`, `DiskSearch`, `ExplicitSizeClaim` (evaluated per target machine)<br>• Add typed methods: `history_metrics`, `history_fetch`, `history_copy`, `history_search`, `claim_size`<br>• Keep capability gating for vanilla `herdr-core` compatibility |
| **`crates/dogr-hc`**<br>`crates/dogr-hc/src/lib.rs` | Discovers `hc`, checks compatibility, manages `hc connect` and world feed | • Negotiate new `hello.features` flags (local and per remote machine)<br>• Wire credit-controlled search streams, `$/cancelRequest`, and scroll-metric updates<br>• Decode RLE styled span responses |
| **`crates/dogr-app`**<br>`crates/dogr-app/src/attached_io.rs`<br>`crates/dogr-app/src/pump.rs` | `attached_io.rs` sets `HISTORY_LINES = 2000` and maps `on_focus(true, true)` to `OnFocus::Claim`; `pump.rs` batches `StreamItem` | • Send `history: 0` when `PagedHistory` is supported<br>• Change `on_focus` so focus forwards `DEC 1004` without claiming size (`OnFocus::Tell` with non-stealing backend semantics); remove implicit `take_size()` on bare click<br>• Trigger `claim_size` only on keyboard input or explicit "Take Control" UI action<br>• Extend `TerminalIo` with async history fetch, range copy, and disk search |
| **`crates/dogr-term`**<br>`crates/dogr-term/src/view.rs`<br>`crates/dogr-term/src/vt.rs`<br>`crates/dogr-term/src/paint.rs`<br>`crates/dogr-term/src/scrollbar.rs` | `paint_frame` consumes `vt::Frame { rows: Vec<Rc<Vec<Cell>>>, ... }`; `scrollbar.rs` casts `u64` to `f32` (`thumb`, `row_at`) | **Reuse `paint.rs` and `scrollbar.rs`; upgrade precision & data source**:<br>1. **`scrollbar.rs`**: Switch thumb/row ratio math from `f32` to `f64` to avoid precision loss above ~16M rows; keep all row coordinates `u64`.<br>2. **`vt.rs`**: Add `Theme`-aware RLE span decoder (`Default`/`Ansi`/`Rgb` + `minimum_contrast`) and shrink local VT scrollback when `PagedHistory` is active.<br>3. **`view.rs` dual mode**:<br>&nbsp;&nbsp;• `Follow` mode: render live local VT active viewport;<br>&nbsp;&nbsp;• `History` mode: lock onto `(seq, sub_wrap)`, render unified backend `terminal.history.fetch` slices, paint blank placeholders on uncached scrollbar drags, debounce (~30–50 ms) and cancel superseded fetches.<br>4. **`History`-mode interactions**: Maintain anchor-based selection highlighting (`(anchor, col)` with edge auto-scroll) + `terminal.history.copy`; run `links.rs` regex/OSC 8 link detection over fetched rows; show read-only scale/pan banner when non-controlling in alt-screen.<br>5. **v1 scope note**: Kitty graphics remain supported on the live active screen; archival of Kitty graphics inside scrolled-off history is deferred past v1. |
| **`crates/dogr-app` Find Panel**<br>`crates/dogr-app/src/find.rs`<br>`crates/dogr-app/src/ui/find_area.rs` | `find.rs` (`snippet`, `window`, `FindLabel`) is pure UI logic backed by local `ghostty_search_*` and `SearchLine { row: u32, ... }` | • Extend `SearchLine` to `{ index, anchor, byte_start, byte_end, visual_row: u64, text }`<br>• Route `find_set` / `find_step` to cancellable `terminal.history.search` with bounded preview pagination<br>• Reuse `find::snippet` and `find::window`; clicking a match fetches `around` the exact wrapped `sub_wrap` and computes `SearchSpan` highlights directly from match ranges |

---

## 9. Phased Implementation Plan

| Phase | Deliverables | Verification Focus |
| --- | --- | --- |
| **Phase 1: Extraction & Segmented Storage (`src/history/`)** | `GhosttyTrackedGridRef` scroll-off extractor + rotating `.styled`/`.idx`/`.plain` writer + `.idx`-last crash recovery + `handover()` flush & `holder_raw_offset` checkpoint + cleanup hooks (`Core::remove`, `CLONE_FORGETS`) + Windows deferred segment unlink | Stable memory under 100+ MB bursts; inline TUI cursor-up rewrites do not pollute disk; restart handover loses/duplicates 0 lines; mid-write crash truncates cleanly; `just check` passes |
| **Phase 2: Exact Metrics, RLE Pagination & Multi-Viewer Control** | `terminal.history.metrics` (`max_display_cols` pruning + per-`cols` LRU exact CJK/Emoji prefix sums), `terminal.history.fetch` (RLE + semantic colors), `terminal.history.copy`, decoupled `FOCUS`/`DEC 1004`, explicit `terminal.claim_size`, `remote/route.rs` forwarding & OpenRPC schema update | Zero visual-row drift on mixed CJK/Emoji at odd `cols`; sub-ms `metrics` at 1M lines; multi-width concurrent browsing with zero focus stealing; finished-terminal reads and remote fallback tests pass |
| **Phase 3: Cancellable Disk Search Service** | `terminal.history.search` over live screen + reverse `seg_*.plain` on `spawn_blocking` with `Arc<AtomicBool>` cancellation, remote `$/cancelRequest` forwarding, exact `{seq, byte_start, byte_end}`, bounded preview streaming | Zero ANSI pollution; fresh bottom lines immediately searchable; sub-second first hit on 100 MB logs; high-frequency queries stay memory-bounded; immediate cancellation on typing |
| **Phase 4: `dogr-desktop` Integration** | `dogr-shell` per-machine capability extensions + `dogr-term` `f64` scrollbar, RLE theme decoder, `Follow`/`History` seamless switching, placeholder painting, anchor selection & links + Find panel integration | Smooth blank-to-populated scrollbar drag; zero flicker scrolling 1 line off bottom; theme switch re-colors history; non-controlling alt-screen scale/pan read-only UX + explicit claim |
