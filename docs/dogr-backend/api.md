# dogr-backend: History API and Search

> Part of the [dogr-backend design](README.md). Sections [4](#4-anchors-exact-reflow-metrics-and-pagination-api) and [7](#7-disk-search-behavior-details-terminalhistorysearch).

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
    { "fg": { "ansi": 1 }, "bg": null, "flags": 1, "uc": { "ansi": 1 } },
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
- Frontends resolve `default` / `ansi(0..255)` / `rgb` against their own active `Theme` (`palette16`, `minimum_contrast`), so light and dark windows viewing the same terminal render accurately and re-theme instantaneously. Optional `uc` carries SGR 58 underline color (omitted when null/default) so colored diagnostics (e.g., curly underlines) survive scrollback.
- Runs map directly into `dogr-term`'s `vt::Cell` vectors and `paint.rs`'s `RunKey` batching.
- `cells` is the number of display cells the row uses, so a client can check its own width computation against the backend's.
- The 20–50× figure is against per-cell JSON. Against raw ANSI text the sizes are comparable. ANSI text, parsed by the client's own `libghostty-vt`, was considered as the wire format: it needs no new schema or decoder, but it loses style deduplication and needs a side array for each row's `(seq, sub_wrap)`. RLE stays for now; revisit it if the span decoder grows beyond a few hundred lines.

### 4.3 Core History Endpoints (`terminal.history.*`)

All history methods live under `terminal.*` to match `herdr-core`'s namespace, CLI generation, OpenRPC schema (`HC_UPDATE_SCHEMA=1 cargo test -p herdr-core --test m0`) and remote routing (`ON_A_TERMINAL`). Handlers and types go into new files (`api/history.rs`, `api/history_types.rs`), because `api.rs` (45.8 KB) is close to the 48 KB cap.

#### 1) `terminal.history.metrics` (Exact Scrollbar Region Calculation)

- **Request**: `{ "terminal", "cols": u16, "rows": u16 }`
- **Why naive `ceil(display_cols / cols)` fails**: a wide character (CJK/Emoji, width 2) cannot be split across a row boundary. Five CJK characters (`display_cols = 10`) at `cols = 5` wrap into **3 visual rows** (`你好_`, `啊世_`, `界`), not `ceil(10 / 5) = 2`. Over tens of thousands of lines the drift breaks scrollbar positioning and `around(visual_row)` jumps. The wrap rule is libghostty's: a wide character that does not fit in the last column moves to the next row and leaves that cell empty.
- **Exact computation from RAM** (no block pruning: the longest line in 1,024 lines almost always exceeds `cols`, so pruning rarely helps):
  1. **Per-segment in-RAM index, evicted LRU by segment**: for each segment, `display_cols: Vec<u32>` (4 B/line, about 4 MB per 1M lines), a `HAS_WIDE` bit per line, and for each wide line a cell-width bitmap (**1 bit per cell entry**: `0` = 1-cell narrow entry, `1` = 2-cell wide entry, compact for CJK and free of invalid `11` states). A segment's index is built lazily from its `.idx` (24 B/line, one sequential read) and, only for `HAS_WIDE` lines, its `.style`. The newest segment, the write buffer and the live region are always resident (small, and they change on every commit). Because 4 GiB of short-line disk history can hold ~140M lines (~560 MB of `display_cols`), the index is a **rebuildable cache with a global RAM budget** (e.g., 64 MiB across all terminals). Evicting by segment, not by terminal, keeps one huge terminal inside the budget instead of overshooting it or rebuilding everything on every miss.
  2. **Line height at width `C`**: `display_cols <= C` is `1`; a line without wide cells is `ceil(display_cols / C)`; a wide line walks its cell-entry bitmap with libghostty's rule (`C == 1` places each entry on its own row without looping). Nothing is read from disk on a warm index.
  3. **Per-`cols` cache**: block prefix sums (1,024 lines per block) for the 4–8 most recently used widths, extended incrementally on append. They cost 8 B per block (about 1 MB per width at 140M lines), so they outlive the per-line index of an evicted segment. `total_visual_rows` is `O(1)` on a cache hit; `visual_row -> (seq, sub_wrap)` is a binary search over blocks plus a scan inside one block, and only that block's segment index has to be rebuilt if it was evicted. A first query at a new width walks the segments one by one through the index builder and drops each index again when over budget.
  4. **Cost targets**: first query at a new width on 1M mostly-ASCII lines in about 5 ms; on 1M CJK-heavy lines in about 150 ms; cached widths in about 1 ms. These are warm-index numbers. The cold path (rebuilding one segment from `.idx`, and a new width over a 4 GiB terminal whose segments were evicted) has no target yet: Phase 2b measures it, and the result decides the 64 MiB budget and whether `display_cols` becomes `u16` with an escape for longer lines. A window being dragged produces many new widths, so the pass runs on a blocking worker, never under the core lock, and is cancellable.
  5. **Must be tested differentially**: reflow random mixed-width lines with this algorithm and with a scratch libghostty `Terminal` at widths including odd `cols` and `cols = 1`; row counts must be identical.
- **Response**: `{ "total_visual_rows": u64, "base_seq": u64, "live_start_seq": u64, "alt_screen": bool, "state": "ok" | "gap" | "disabled" | "building" }`. `"building"` means the pass for this `cols` is still running (cold start, new width, evicted segments) and did not finish within about 200 ms: the response then carries `progress: f32` (0..1) and no row counts, the pass keeps running, and the client keeps its previous scrollbar and repeats the same request after about 250 ms, which attaches to the running pass. `live_start_seq == committed_next_seq`; rows with `seq >= live_start_seq` (including `pending_rows` and the active screen) are volatile (section [3.1](storage.md#31-primary-vs-alternate-screen-and-mutable-viewport-semantics)). `state` reports what was observed, not what is assumed.

#### 2) `terminal.history.fetch` (Anchor- or Row-Based Slice Fetch)

- **Request**:
  - `terminal`: terminal address (`t7`, name, or `machine/t7`)
  - `cols: u16`, `rows: u16`: the caller's viewport (applied per request)
  - `target`: one of:
    - `{ "before": anchor }`: older visual rows strictly before `anchor`
    - `{ "after": anchor }`: newer visual rows strictly after `anchor`
    - `{ "around": { "anchor": anchor } | { "visual_row": u64 } }`: rows centered on an anchor or a scrollbar coordinate
    - `{ "tail": true, "scroll_up"?: u64, "scroll_cols"?: u16 }`: the latest bottom visual rows, optionally shifted upward by `scroll_up` visual rows (used when leaving `Follow` mode, section [6.1](runtime.md#61-hybrid-live-stream-follow-and-unified-history-history)). `scroll_up` is counted at `scroll_cols` (default: `cols`). The position found that way is re-expressed at `cols` by cell offset inside its logical line (`sub_wrap' = floor(sub_wrap * scroll_cols / cols)`), so a non-controller whose local VT has the PTY grid lands on the same text. The result can differ by one row at wide characters
  - `limit: u32`: maximum visual rows (server-capped, e.g., 512)
- **Response**:
  - `styles`, `links`, `rows`: RLE styled visual rows (section [4.2](#42-wire-row-format-rle-styled-spans--semantic-color-table))
  - `head_anchor`, `tail_anchor`: boundary anchors of the slice
  - `has_more_before: bool`, `has_more_after: bool`
  - `first_visual_row: u64`, `total_visual_rows: u64`, `live_start_seq: u64`
  - `clamped: bool`: an anchor below `base_seq` (evicted) is clamped to the oldest retained row instead of failing, and this flag is set so the client can show "older output was removed"

#### 3) `terminal.history.copy` (Cross-Page & Cross-Boundary Selection Copy)

- **Request**: `{ "terminal", "cols": u16, "start_anchor", "start_col": u16, "end_anchor", "end_col": u16 }`
- **Response**: `{ "text": String }`: plain text reconstructed across evicted frontend pages and across the disk/live-screen boundary, with soft wraps joined back into logical lines as in standard terminal copy.

---

## 7. Disk Search Behavior Details (`terminal.history.search`)

- **Request**: `{ "terminal", "query": String, "cols"?: u16, "before"?: { "seq": u64, "byte_offset": u32 }, "preview_limit"?: u32, "count_limit"?: u32 }`
  - `before`: only matches strictly older than this position; absent means "start from the newest line". `count_limit` (default 10,000; `0` = do not count) bounds how far the scan goes after the preview is full. Case and regex flags are not in v1 of this request: they are added together with the decision on open question [2](rollout.md#10-open-questions-and-non-goals), and the server must not hard-code a mode before that.
  - Returns `{ "channel": u32 }` on a framed connection: a credit-controlled stream of newline-delimited JSON progress/result messages.
- **Streamed messages**:
  - `{ "type": "matches", "items": [{ "seq": u64, "byte_start": u32, "byte_end": u32, "preview": String, "visual_row"?: u64 }], "total": u64, "next_before"?: { "seq": u64, "byte_offset": u32 } }`: `next_before` is the cursor at the oldest item sent so far and is absent once the start of history was reached. It arrives with the matches, so the client can page as soon as the preview is full, without waiting for the count.
  - `{ "type": "progress", "total": u64 }` (emitted once `preview_limit` is filled, then periodically, while older matches are still being counted)
  - `{ "type": "done", "total": u64, "capped": bool }`: `capped` is true when counting stopped at `count_limit`, and the UI shows `10000+`.

1. **Live-First Reverse Chunked Scan**:
   - Search starts from the **newest live active-screen lines** first, then scans the write buffer and `seg_*.text` segments backwards in chunks (e.g., 256 KiB per chunk) on a `spawn_blocking` worker. Fresh bottom errors appear immediately, and older matches stream in progressively. Matches inside the live region (`seq >= live_start_seq`) have volatile anchors (section [3.1](storage.md#31-primary-vs-alternate-screen-and-mutable-viewport-semantics)).
2. **Exact Match Coordinates for Wrapped Jumping**:
   - Each match carries `{ "seq": u64, "byte_start": u32, "byte_end": u32, "preview": String }` (plus optional `visual_row: u64` when `cols` is supplied).
   - Clicking a match on a long wrapped logical line lets the backend compute the **exact `sub_wrap`** containing `byte_start..byte_end` under the caller's `cols`, and lets the frontend render exact `SearchSpan` highlights on visible rows without client-side re-matching.
3. **Stateless Bounded Preview Streaming**:
   - To prevent high-frequency queries (e.g., `"e"` matching 50,000 lines) from exhausting memory or clogging the socket, a search streams at most `preview_limit` newest matches (default 200) while continuing to count older ones (`FindLabel::Searching(total)`) **only up to `count_limit`**. Without that bound, every keystroke on a 4 GiB history would scan all of it just to print a number.
   - `total` counts matches older than the `before` cursor, or the whole history when `before` is absent.
   - Scrolling deeper into the match list invokes `terminal.history.search` again with the **stateless cursor** `before: next_before` (`{ seq, byte_offset }`) and `count_limit: 0`, because the client keeps the total of the first request. This requires zero server-side search session state or leak-prone TTL cleanup. The cursor stays valid across eviction (an evicted position is clamped to the oldest retained line).
4. **Immediate Cooperative Cancellation**:
   - Every keystroke cancels the previous search via `$/cancelRequest` (cancelling the worker through `Cancellation` and forwarding across remote hops) so stale disk I/O stops within one chunk read.
