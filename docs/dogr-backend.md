# dogr-backend Architecture and Migration Plan

> Status: Design proposal (based on the `mithyer/herdr-core` fork, targeting `dogr-desktop` and multi-frontend workflows)

This document outlines the architectural transition from `herdr-core` to `dogr-backend`, defining clear boundaries between **`dogr-backend`** and **`dogr-desktop`**, persistent disk storage and indexing, anchor-based history pagination, multi-viewer sizing without focus preemption, virtualized viewport rendering, and disk-backed text search.

---

## 1. Background and Goals

### 1.1 Current Limitations in `herdr-core`

| Dimension | Current `herdr-core` Implementation | Limitations |
| --- | --- | --- |
| **Content storage** | `holder` keeps a 1 MiB circular tail buffer `Term.tail` (`crates/herdr-core/src/holder.rs`); `core` holds an in-memory `libghostty-vt` screen in `State.screens` capped by default at 5 MiB (`history_mb`), writing `<state>/screens/<addr>.snap` to disk only on exit (`crates/herdr-core/src/runtime.rs`) | Scrollback older than 5 MiB is evicted and lost; history cannot be treated as a durable, searchable archive |
| **Fetching and display** | `dogr-desktop` hardcodes `history: 2000` in `terminal.attach` (`crates/dogr-app/src/attached_io.rs`) and runs a second local `libghostty-vt` in `dogr-term` capped at 10,000 lines / 10 MB (`crates/dogr-term/src/vt.rs`) | Output prior to the latest 2,000 lines cannot be viewed in the desktop pane upon attach or reconnect |
| **Multi-viewer sizing** | `herdr-core` has no explicit size owner; focusing a pane sends `focus(true)` and steals the shared PTY grid size (`crates/herdr-core/src/viewers.rs`) | Multiple windows or devices viewing the same terminal fight over PTY dimensions, triggering repeated `SIGWINCH` reflows |
| **Scrolling and search** | Both scrollbar metrics and text search depend on the frontend's local in-memory `libghostty-vt` (`crates/dogr-term/src/view.rs`, `crates/dogr-app/src/find.rs`) | Prevents sparse virtualized scrollbar jumping with asynchronous loading and full-history disk search |

### 1.2 Target Architecture Goals

1. **Disk-backed terminal content**: `dogr-backend` persists primary-screen output to disk so terminal history is no longer bounded by the 5 MiB in-memory scrollback cap.
2. **Anchor-based history pagination**: Every history response returns `head_anchor` and `tail_anchor` boundaries so clients can fetch older, newer, or surrounding slices deterministically.
3. **Non-preemptive `attach`**: `attach` returns current bottom content/anchors and live incremental updates without taking over or interrupting the backend's continuous recording.
4. **Per-viewer scroll metrics**: `dogr-backend` computes total scrollable size from the viewer's requested `cols` and stored content; multiple frontends view concurrently without fighting over sizes, while still allowing explicit preemption to become the active PTY controller.
5. **Virtualized asynchronous scrollbar rendering**: Dragging the scrollbar to an uncached position renders blank placeholders immediately, debounces/cancels stale requests, fetches the slice asynchronously, and paints the lines once received.
6. **Disk-backed text search with jump & preview**: `dogr-backend` searches sanitized plain text on disk, returning surrounding context snippets and match anchors so the frontend can preview matches and jump directly to them.

---

## 2. Overall Architecture and Responsibility Split

```text
  [Child Process] ──▶ [OS PTY] ──▶ [holder process (retained for process survival)]
                                        │ raw PTY bytes (TURN = 8 KiB)
                                        ▼
                       ┌──────────────────────────────────────────────────────┐
                       │              dogr-backend (core fork)                │
                       │                                                      │
                       │  1. Live VT Parser (OSC 7501 / title / alt_screen)   │
                       │  2. Layered Disk Engine (per terminal_id directory)  │
                       │     ├─ styled.seg   Styled logical-line segments     │
                       │     ├─ line.idx     Fixed-width index (seq/off/cols) │
                       │     └─ plain.txt    Sanitized plain text for search  │
                       │  3. RPC & Streaming API                              │
                       │     ├─ attach()              Tail state + live delta │
                       │     ├─ history.scroll_metrics(cols)  Total rows      │
                       │     ├─ history.fetch(anchor/row, cols) Styled slices │
                       │     ├─ history.copy_range(a1, a2)    Cross-page copy │
                       │     ├─ history.search(query)     Disk search+preview │
                       │     └─ claim_size()          Explicit PTY controller │
                       └──────────┬───────────────────────────┬───────────────┘
                                  │ (per-viewer reflow)       │ (snippets + anchors)
           ┌──────────────────────┼───────────────────────────┼─────────────────────┐
           ▼                      ▼                           ▼                     ▼
  [dogr-desktop main]    [dogr-desktop float/split]    [Other clients]       [CLI / Agents]
  (cols = 140)           (cols = 60)                   (cols = 45)
    ├─ Follow mode: consumes live incremental stream at the bottom
    ├─ History mode: scrollbar.rs thumb ─▶ blank placeholder ─▶ debounced fetch ─▶ vt::Frame ─▶ paint_frame()
    └─ Find panel: find.rs snippets/window ─▶ backend preview list ─▶ click anchor to jump & highlight
```

### Component Ownership Table

| Capability | Owner | Responsibilities |
| --- | --- | --- |
| **PTY ownership & crash isolation** | `holder` (reused) | Retain the dual-process `crates/herdr-core/src/holder.rs` model so child programs survive backend restarts and upgrades |
| **Disk persistence & indexing** | **`dogr-backend`** | Continuously parse primary-screen output into logical lines and flush segments/indices asynchronously while keeping a hot tail cache in memory |
| **Anchor generation & boundary fetch** | **`dogr-backend`** | Emit monotonic, immutable `head_anchor` and `tail_anchor` values per slice; serve `before`, `after`, and `around` queries |
| **Non-preemptive `attach` stream** | **`dogr-backend`** | Run an independent parser and disk writer regardless of attached viewers; disconnecting or slow viewers never truncate backend state |
| **Scroll region calculation** | **`dogr-backend`** (compute)<br>**`dogr-desktop`** (draw) | Backend computes `total_visual_rows` for a requested `cols`; frontend `scrollbar.rs` maps row counts and offsets to thumb geometry |
| **Multi-viewer sizing & controller preemption** | **`dogr-backend`** (arbitrate & reflow)<br>**`dogr-desktop`** (adapt & claim) | Backend reflows primary/history lines independently per viewer `cols`; remove implicit focus stealing, allow explicit preemption via `claim_size`, and scale/pan non-controlling full-screen views |
| **Virtualized viewport & async painting** | **`dogr-desktop`** (`dogr-term`) | Maintain sparse anchor-indexed page caches; paint blank placeholders while dragging, debounce/cancel stale fetches, and convert returned lines into `vt::Frame` for `paint_frame` |
| **Disk search, previews & jumping** | **`dogr-backend`** (search)<br>**`dogr-desktop`** (UI) | Backend runs cancellable chunked search over `plain.txt` and returns preview lines + anchors; `find_area.rs` / `find.rs` display results and jump via anchor fetch |

---

## 3. Persistent Storage and Index Layout (`dogr-backend`)

### 3.1 Primary Screen vs. Alternate Screen Separation

Interactive full-screen programs (TUI apps) must be separated from primary-screen history so cursor-addressed frame redraws do not flood disk storage or pollute search results:

1. **Primary Screen**:
   - Process carriage returns (`\r`), backspaces (`\x08`), and line-editing overwrites in the VT parser, then append finalized logical lines (delimited by hard newlines `\n`) into the disk segments, line index, and plain-text search stream.
   - An active incomplete line (e.g., an in-place progress bar or shell prompt) remains in a hot in-memory tail buffer until committed by a newline or stabilized.
2. **Alternate Screen (e.g., `vim`, `claude`, `htop`)**:
   - Cursor-positioned redraws inside the alternate screen do **not** enter the persistent scrollback or plain-text search index; only live state and entry/exit boundaries are tracked.
   - Wheel scrolling inside a live alternate-screen program continues to route wheel input to the application, with optional final-frame archival when exiting alternate mode.

### 3.2 Per-Terminal Three-File Storage Layout

Under `<state>/history/<terminal_id>/`, each terminal maintains three append-oriented structures (keeping a recent hot window in memory and flushing to disk asynchronously on a background writer thread so PTY `pump` threads never block on disk I/O):

| File / Structure | Format | Purpose |
| --- | --- | --- |
| **`styled.seg`** (segment data) | Sequentially appended styled logical-line records (UTF-8 text, SGR color/attribute runs, OSC 8 hyperlinks, wide-cell flags) | Enables `O(1)` random-access reads by byte offset and server-side reflow into structured render rows for any `cols`, avoiding second-pass VT parsing on the client |
| **`line.idx`** (fixed-width line index) | Fixed-size record per logical line:<br>`seq: u64` (monotonic logical line ID)<br>`seg_offset: u64`, `seg_len: u32`<br>`plain_offset: u64`, `plain_len: u32`<br>`display_cols: u32` (unwrapped display width in cells)<br>`flags: u16` (empty line, image marker, alt-exit boundary, etc.) | 1) Direct `O(1)` offset lookup by `seq`;<br>2) Pure integer arithmetic to compute total wrapped visual rows for any `cols` without reading line payloads |
| **`plain.txt`** (search stream) | Sanitized UTF-8 logical lines with all ANSI escape sequences and `\r` overwrite noise stripped (`\n`-delimited, aligned with `plain_offset`/`plain_len` in `line.idx`) | Allows fast forward/reverse chunked disk search and immediate extraction of surrounding context snippets |

### 3.3 Disk Quota and Lifecycle

- Even with disk-backed history, enforce configurable retention limits (e.g., per-terminal disk budget `max_history_disk_mb` and global retention policies) to protect against runaway infinite-output loops. When pruning older segments, evict whole segment files from the front while keeping `seq` strictly monotonic and never reused.

---

## 4. Anchor Specification and Pagination API

### 4.1 Anchor Definition

**Never use wrapped visual row numbers as anchors.** Any window resize triggers reflow and invalidates all visual row numbers.

Anchors must bind to immutable logical lines:

```json
{
  "seq": 482910,
  "sub_wrap": 0
}
```

- `seq`: Monotonic logical line ID (hard newline boundary), immutable for the lifetime of the terminal.
- `sub_wrap`: Zero-based wrapped slice index within that logical line under the caller's `cols` (used when a single ultra-long logical line spans across viewport boundaries).

### 4.2 Core History Endpoints

#### 1) `history.fetch` (Anchor- or Position-Based Slice Fetch)

- **Request**:
  - `terminal`: Terminal address
  - `cols`, `rows`: Caller's viewport dimensions (**applied independently per request**)
  - `target`: Boundary selector (one of):
    - `{ "before": head_anchor }`: Fetch older lines strictly before `head_anchor`
    - `{ "after": tail_anchor }`: Fetch newer lines strictly after `tail_anchor`
    - `{ "around": anchor_or_visual_row }`: Fetch lines centered on a jump anchor or scrollbar `visual_row`
  - `limit`: Maximum number of visual rows to return
- **Response**:
  - `rows`: Structured styled render rows (directly mappable to `dogr-term` `vt::Cell` vectors)
  - `head_anchor`: Anchor of the first returned visual row
  - `tail_anchor`: Anchor of the last returned visual row
  - `has_more_before`: `bool`
  - `has_more_after`: `bool`
  - `first_visual_row`: Starting visual row coordinate under the requested `cols`
  - `total_visual_rows`: Current total visual row count under the requested `cols`

#### 2) `history.scroll_metrics` (Scrollbar Region Calculation)

- **Request**: `{ "terminal", "cols", "rows" }`
- **Computation**: Sums wrapped line heights from `display_cols` in `line.idx` (accelerated with block-level prefix sums, e.g., every 1,024 logical lines):
  $$\text{visual\_rows(line)} = \max\left(1, \left\lceil \frac{\text{display\_cols}}{\text{cols}} \right\rceil\right)$$
  Even at 1,000,000 logical lines, scanning integer records or prefix sums completes in milliseconds **without touching `styled.seg` or `plain.txt`**.
- **Response**: `{ "total_visual_rows", "live_tail_seq", "alt_screen" }`. Updates can also be pushed incrementally as new lines arrive or when `cols` changes.

#### 3) `history.copy_range` (Cross-Page Selection Copy)

- **Request**: `{ "terminal", "start_anchor", "start_col", "end_anchor", "end_col" }`
- **Response**: Plain text spanning the full selection range, ensuring copy works even when a drag selection spans pages evicted from the frontend's local cache.

---

## 5. Non-Preemptive `attach` and Multi-Frontend Sizing Policy

### 5.1 Recording Ownership Remains in `dogr-backend`

- `dogr-backend`'s live VT parser and disk writer run continuously as the single source of truth regardless of how many clients are attached.
- Calling `attach`:
  1. Returns terminal metadata, the current bottom viewport slice (with `head_anchor` / `tail_anchor`), and initial scroll metrics;
  2. Streams live incremental updates for the active bottom region;
  3. Never lets a slow, disconnected, or reconnecting viewer alter or truncate backend history.

### 5.2 Multi-Frontend Sizing: Per-Viewer History Reflow + Preemptible PTY Controller

To support multiple frontends of different widths simultaneously without tug-of-war on every window focus change, **history/primary viewing** and **active PTY control** are separated:

1. **Primary output & history (zero preemption, satisfies all viewers simultaneously)**:
   - Every frontend passes its own `(cols, rows)` to `history.scroll_metrics` and `history.fetch`.
   - A wide desktop pane (140 cols), a narrow split/float (60 cols), and a mobile client (45 cols) each receive lines wrapped specifically to their own width without affecting one another.
2. **Underlying PTY dimensions & full-screen control (no focus stealing, explicit preemption allowed)**:
   - **Remove implicit focus-based resizing**: Focusing a window or scrolling history must no longer send `SIGWINCH` or steal the PTY size (eliminating the focus-stealing conflict caused by `OnFocus::Tell` in `crates/dogr-app/src/attached_io.rs`).
   - **Explicit controller preemption**: Any frontend can explicitly preempt and become the active PTY size controller (e.g., via `claim_size` when taking active interactive control), updating the real OS PTY `(cols, rows)` to match that controller. Another viewer can likewise preempt when taking over interactive control.
   - **Graceful non-controller adaptation**: While another viewer owns the PTY size (especially inside an alternate-screen TUI or fixed-column layout), non-controlling viewers render the controller's grid using **proportional scaling or horizontal panning** instead of stealing PTY dimensions back.
   - **Important pitfall to avoid**: Do not set the OS PTY to an artificially huge width (such as 512 columns) hoping clients can rewrap live output—CLI tools (`cargo`, progress bars, `ls`, `readline`) rely on `TIOCSWINSZ` for cursor math and progress bar widths and will break.

---

## 6. `dogr-desktop` Integration Mapping

Based on `/Users/ray/Documents/wiki/herdogr-v2/dogr-desktop`, the existing layered crate structure maps cleanly to the new backend:

| `dogr-desktop` Crate / File | Current State | Required Changes |
| --- | --- | --- |
| **`dogr-shell`**<br>`dogr-shell/src/live.rs`<br>`dogr-shell/src/herdr/attachment.rs` | Defines `Live`, `Terminals`, `Capability`, and `StreamItem`; `HerdrLive::attach` sends `history: options.history_lines` | • Add capabilities: `PagedHistory`, `BackendScrollMetrics`, `DiskSearch`, `ExplicitSizeClaim`<br>• Add backend calls: `scroll_metrics`, `fetch_history`, `copy_range`, `search_history`, `claim_size`<br>• Keep capability gating so `herdr-core` compatibility remains intact |
| **`crates/dogr-hc`**<br>`crates/dogr-hc/src/lib.rs` | Discovers `hc`, checks compatibility, manages `hc connect` and world feed | Support `dogr-backend` binary/handshake discovery and forward scroll-metric updates and incremental search events |
| **`crates/dogr-app`**<br>`crates/dogr-app/src/attached_io.rs`<br>`crates/dogr-app/src/pump.rs` | `attached_io.rs` hardcodes `HISTORY_LINES = 2000` and sets `OnFocus::Tell`; `pump.rs` batches `StreamItem` delivery | • Stop requesting 2,000-line full VT replays on every `attach`<br>• Change `OnFocus` so focus alone never steals PTY size; expose explicit preemption via `claim_size`<br>• Extend `TerminalIo` with async history fetch, range copy, and disk search methods |
| **`crates/dogr-term`**<br>`crates/dogr-term/src/view.rs`<br>`crates/dogr-term/src/vt.rs`<br>`crates/dogr-term/src/paint.rs`<br>`crates/dogr-term/src/scrollbar.rs` | `paint_frame` already consumes pure `vt::Frame { rows: Vec<Rc<Vec<Cell>>>, ... }`; `scrollbar.rs` is pure arithmetic (`thumb`, `row_at`, `grab`) | **Reuse `paint.rs` and `scrollbar.rs`; replace the data source in `view.rs`**:<br>1. **Dual-mode viewport**:<br>&nbsp;&nbsp;• `Follow` mode (at bottom): renders live tail stream updates;<br>&nbsp;&nbsp;• `History` mode (scrolled up): locks onto the visible anchor while background output updates `total_visual_rows` (shrinking the thumb without snapping the viewport to the bottom).<br>2. **Fast scrollbar dragging & async painting**:<br>&nbsp;&nbsp;• Convert thumb position via `scrollbar::row_at` using backend `total_visual_rows`;<br>&nbsp;&nbsp;• Render blank placeholder rows immediately when dragging into an uncached range;<br>&nbsp;&nbsp;• Debounce (~30–50 ms) and cancel superseded in-flight fetch requests;<br>&nbsp;&nbsp;• Map returned styled rows into `vt::Frame` and invoke `paint_frame()` (producing the blank-to-populated transition). |
| **`crates/dogr-app` Find Panel**<br>`crates/dogr-app/src/find.rs`<br>`crates/dogr-app/src/ui/find_area.rs` | `find.rs` (`snippet`, `window`, `FindLabel`) is pure UI logic; currently backed by local `ghostty_search_*` via `SearchLine` and `SearchProgress` | • Extend `SearchLine` (`crates/dogr-term/src/vt.rs`) from in-memory `row: u32` to carry `anchor`, `visual_row`, and preview text<br>• Route `find_set` / `find_step` to async `history.search` with cancellation on keystroke<br>• Keep `find::snippet` and `find::window` for preview rendering; clicking a match invokes `fetch_history(around: anchor)` and computes `SearchSpan` highlights on visible rows |

---

## 7. Disk Search Behavior Details

1. **Reverse Chunked Search with Incremental Streaming**: Scan `plain.txt` backwards from the newest output toward the oldest so recent matches appear and become clickable immediately, while total match counts stream in (`FindLabel::Searching(total)`).
2. **Immediate Cancellation on Input Change**: Cancel stale in-flight searches via `$/cancelRequest` whenever the query changes so disk I/O does not pile up during typing.
3. **Drift-Free Jumping**: Because each match carries an immutable `seq` anchor, clicking a match in the preview list jumps accurately to the exact line even while the terminal is actively printing new output at the bottom.

---

## 8. Phased Implementation Plan

| Phase | Deliverables | Verification Focus |
| --- | --- | --- |
| **Phase 1: Storage Engine** | Primary/alt-screen separation + async `styled.seg` / `line.idx` / `plain.txt` writer + hot tail cache | Stable memory footprint under 100+ MB output bursts; PTY `pump` latency unaffected by disk flushes |
| **Phase 2: Anchors, Metrics & Multi-Viewer Control** | `history.scroll_metrics`, `history.fetch`, `history.copy_range`, non-preemptive `attach`, explicit `claim_size` preemption | Millisecond `scroll_metrics` at 1M lines across arbitrary `cols`; concurrent multi-width browsing with explicit controller handoff |
| **Phase 3: Disk Search Service** | Cancellable reverse chunked `history.search` with context snippets and match anchors | Zero ANSI escape pollution in search matches; sub-second first results on large logs |
| **Phase 4: `dogr-desktop` Integration** | `dogr-shell` capability extensions + `dogr-term` sparse page cache & async placeholder painting + find panel backend hookup | Smooth scrollbar jump from blank placeholder to rendered content; click-to-jump search previews |
