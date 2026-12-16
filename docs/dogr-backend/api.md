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
- `cells` is the number of display columns the row's run texts take (a wide character counts 2; the empty spacer cells that follow it are not sent), so a client can check its own width computation against the backend's: the sum of the widths of the run texts equals `cells`.
- With `plain: true` (section [4.3](#43-core-history-endpoints-terminalhistory), `fetch`) every cell counts as unstyled and unlinked: `styles` holds only the default style (`{ "fg": "default", "bg": null, "flags": 0 }`, so `s` is 0 everywhere), `links` is empty, and a row is one run (none for an empty row) whose text is the row's text. `cells` is the same.
- The 20–50× figure is against per-cell JSON. Against raw ANSI text the sizes are comparable. ANSI text, parsed by the client's own `libghostty-vt`, was considered as the wire format: it needs no new schema or decoder, but it loses style deduplication and needs a side array for each row's `(seq, sub_wrap)`. RLE stays for now; revisit it if the span decoder grows beyond a few hundred lines.

### 4.3 Core History Endpoints (`terminal.history.*`)

All history methods live under `terminal.*` to match `dogr-backend`'s namespace, CLI generation, OpenRPC schema (`DGRN_UPDATE_SCHEMA=1 cargo test -p dogr-backend --test m0`) and remote routing (`ON_A_TERMINAL`). Handlers and types go into new files (`api/history.rs`, `api/history_types.rs`), because `api.rs` was close to the 48 KB cap (the machine and network handlers have since moved to `api/machines.rs`).

#### 1) `terminal.history.metrics` (Exact Scrollbar Region Calculation)

- **Request**: `{ "terminal", "cols": u16, "rows": u16 }`. `cols` is at least 1 (`invalid_params` for 0). A one-column terminal cannot hold a wide character (libghostty drops it) and cuts a character made of several code points (a flag, a family, a Devanagari conjunct) apart, so the rows at `cols = 1` are not taken from a terminal that narrow: the text is laid out at 2 columns and every row is cut into one row per character, a wide one keeping its spacer. That is the rule the index counts by (one row per entry), so the count and `fetch` agree at 1 as at any width. `rows` does not change the count: a viewer sends the same two numbers it sends `fetch`.
- **Why naive `ceil(display_cols / cols)` fails**: a wide character (CJK/Emoji, width 2) cannot be split across a row boundary. Five CJK characters (`display_cols = 10`) at `cols = 5` wrap into **3 visual rows** (`你好_`, `啊世_`, `界`), not `ceil(10 / 5) = 2`. Over tens of thousands of lines the drift breaks scrollbar positioning and `around(visual_row)` jumps. The wrap rule is libghostty's: a wide character that does not fit in the last column moves to the next row and leaves that cell empty.
- **Exact computation from RAM** (no block pruning: the longest line in 1,024 lines almost always exceeds `cols`, so pruning rarely helps):
  1. **Per-segment in-RAM index, evicted LRU by segment**: for each segment, `display_cols: Vec<u32>` (4 B/line, about 4 MB per 1M lines), a `HAS_WIDE` bit per line, and for each wide line a cell-width bitmap (**1 bit per cell entry**: `0` = 1-cell narrow entry, `1` = 2-cell wide entry, compact for CJK and free of invalid `11` states). A segment's index is built lazily from its `.idx` (24 B/line, one sequential read) and, only for `HAS_WIDE` lines, its `.style`. The newest segment, the write buffer and the live region are always resident (small, and they change on every commit). Because 4 GiB of short-line disk history can hold ~140M lines (~560 MB of `display_cols`), the index is a **rebuildable cache with a global RAM budget** (e.g., 64 MiB across all terminals). Evicting by segment, not by terminal, keeps one huge terminal inside the budget instead of overshooting it or rebuilding everything on every miss.
  2. **Line height at width `C`**: `display_cols <= C` is `1`; a line without wide cells is `ceil(display_cols / C)`; a wide line walks its cell-entry bitmap with libghostty's rule (`C == 1` places each entry on its own row without looping). Nothing is read from disk on a warm index.
  3. **Per-`cols` cache**: block prefix sums (1,024 lines per block) for the 4–8 most recently used widths, extended incrementally on append. They cost 8 B per block (about 1 MB per width at 140M lines), so they outlive the per-line index of an evicted segment. `total_visual_rows` is `O(1)` on a cache hit; `visual_row -> (seq, sub_wrap)` is a binary search over blocks plus a scan inside one block, and only that block's segment index has to be rebuilt if it was evicted. A first query at a new width walks the segments one by one through the index builder and drops each index again when over budget.
  4. **Cost targets**: first query at a new width on 1M mostly-ASCII lines in about 5 ms; on 1M CJK-heavy lines in about 150 ms; cached widths in about 1 ms. Phase 2b measured them (`history/metrics/bench.rs`, 1M lines, release build, macOS): mostly ASCII 4 ms for the first width and 1 ms for a new one, CJK-heavy 33 ms and 17 ms, cached 0.0001 ms, so all three targets are met with room. The cold path costs the same as the first width, because rebuilding an index is one sequential read of `.idx` (and of `.style` for wide lines): after a restart, or with every index evicted from a 1 MiB cache, a new width took 4 to 5 ms (ASCII) and 25 to 32 ms (CJK). The index takes 1.7 MiB (ASCII) to 7.3 MiB (CJK) per million lines, so the 64 MiB cap holds about 9 to 36 million lines, and a 4 GiB terminal (50 to 90 million lines, not measured) would cost about 0.2 to 0.4 s (ASCII) or 1.5 to 3 s (CJK) for a new width while its indexes are evicted. That is why the 64 MiB cap and `u32` `display_cols` stay. A window being dragged produces many new widths, so the pass runs on a blocking worker, never under the core lock, and is cancellable. Because a `"building"` reply ends the request, `$/cancelRequest` can no longer reach the pass, so the pass is **owned by the core, not by the request**: it is keyed by `(terminal, cols)`; at most 4 passes run per terminal (a fifth width cancels the one asked about least recently); a pass nobody has asked about for about 5 s is cancelled (the client's re-ask every ~250 ms keeps it alive); and `terminal.rm`, history turned off and finishing a `--rm` terminal cancel it. The expensive part, building one segment's index, is shared by all widths (one build in flight per segment, other passes wait for it) and what a cancelled pass already built stays in the index cache, so dragging a window across 20 widths never starts 20 scans of the same disk.
  5. **Must be tested differentially**: reflow random mixed-width lines with this algorithm and with a scratch libghostty `Terminal` at widths from 2 up, odd ones included; row counts must be identical. At `cols = 1` the rows are not the scratch terminal's own (see the request above), so there the count is checked against `reflow`'s rows.
- **Response**: `{ "total_visual_rows": u64, "base_seq": u64, "live_start_seq": u64, "alt_screen": bool, "state": "ok" | "gap" | "disabled" | "building" }`. `"building"` means the pass for this `cols` is still running (cold start, new width, evicted segments) and did not finish within about 200 ms: the response then carries `progress: f32` (0..1) and no row counts, the pass keeps running (owned by the core, step 4), and the client keeps its previous scrollbar and repeats the same request after about 250 ms, which attaches to the running pass. `live_start_seq == committed_next_seq`; rows with `seq >= live_start_seq` (including `pending_rows` and the active screen) are volatile (section [3.1](storage.md#31-primary-vs-alternate-screen-and-mutable-viewport-semantics)). `state` reports what was observed, not what is assumed.
  - `total_visual_rows` is the rows of the stored lines plus the live screen's rows (blank rows below the cursor included, the same lines `fetch` pages over); it is left out for `building` and `disabled`. `disabled` is a terminal with no stored history (`history_disk_mb = 0`) and carries no bounds. `gap` is `history.healthy() == false`: the writer is losing lines ([storage.md 3.6](storage.md#36-limits-and-privacy)); the rows are still counted, and are those of the lines that were kept. A count that hit a disk error is `unavailable` ("try again"), not a state.
  - **A finished terminal** is counted from its stored history like a live one. Its history stays open while a viewer keeps asking (`keep`, 30 s after the last ask, then the 0.5 s quiet check closes it), because the counts and a pass that is still building live in the open history; without that every ask would reopen it and a long history would never finish counting.

#### 2) `terminal.history.fetch` (Anchor- or Row-Based Slice Fetch)

- **Request**:
  - `terminal`: terminal address (`t7`, name, or `machine/t7`)
  - `cols: u16`, `rows: u16`: the caller's viewport (applied per request)
  - `target`: one of:
    - `{ "before": anchor }`: older visual rows strictly before `anchor`
    - `{ "after": anchor }`: newer visual rows strictly after `anchor`
    - `{ "around": { "anchor": anchor } | { "visual_row": u64 } }`: rows centered on an anchor or a scrollbar coordinate
    - `{ "tail": true, "scroll_up"?: u64, "scroll_cols"?: u16 }`: the latest bottom visual rows, optionally shifted upward by `scroll_up` visual rows (used when leaving `Follow` mode, section [6.1](runtime.md#61-hybrid-live-stream-follow-and-unified-history-history)). `scroll_up` is counted at `scroll_cols` (default: `cols`). The position found that way is re-expressed at `cols` by cell offset inside its logical line (`sub_wrap' = floor(sub_wrap * scroll_cols / cols)`), so a non-controller whose local VT has the PTY grid lands on the same text. The result can differ by one row at wide characters
  - `limit: u32`: maximum visual rows. Without `limit` (or `0`) a page is as tall as `rows`; the server never returns more than 512.
  - `max_bytes: u32` (optional, at least 1; feature `history_fetch_options`): the most the page may cost a viewer that keeps it. A row costs 64, each of its runs 48 plus its text in bytes, and a run with a link adds the link's text; the same rows always cost the same, in any client (an estimate of what a viewer holds for them, not a measure of the JSON on the wire). A page over it is cut at the end away from the place asked for, so what the viewer asked about stays: `before` and `tail` keep the newest rows, `after` the oldest, and `around` grows outward from the one it is centered on, a row above and then a row below in turn. A side stops at the first row it cannot afford and the other side goes on with what is left, so the rows kept above and below can differ in number, and a larger `max_bytes` can give a different page that does not hold every row of the smaller one's (the viewer pages from the anchors, so no row is lost). `has_more_before` or `has_more_after` is then true on the side that was cut, `head_anchor`, `tail_anchor` and `first_visual_row` are those of the page that is sent, and the viewer pages on from that anchor as from any page, so paging with `max_bytes` still reaches every row once. One row always stays, however much it costs, so a page is never empty because of the budget. `max_bytes: 0` is `invalid_params`. Without it a page is as tall as `limit` says.
  - `plain: bool` (optional, default false; feature `history_fetch_options`): send the text only, no styles and no links (section [4.2](#42-wire-row-format-rle-styled-spans--semantic-color-table)). For a search preview or a copy, which draw no colors; the rows cost less for `max_bytes`, too, because a row is one run.
  - A core without `history_fetch_options` ignores both, so a client that needs the budget checks `hello.features` first and cuts the page itself otherwise.
  - Exactly one of `before`, `after`, `around` and `tail` must be set, and `scroll_up` / `scroll_cols` only go with `tail`; anything else is `invalid_params`, and so are `cols = 0` and `scroll_cols = 0`. `tail` without `scroll_up` is the true end. `around` takes exactly one of `anchor` and `visual_row`, else `invalid_params`. `visual_row` is a scrollbar row: counted from 0 at the oldest readable row, at `cols`, the rows `metrics` counts. The call asks for the counts like `metrics` does and waits about 200 ms; while the width is still `building` it is `unavailable` ("ask terminal.history.metrics until it says ok, then fetch around the row"). A row past the last one gives the page around the newest row.
- **Response**:
  - `styles`, `links`, `rows`: RLE styled visual rows (section [4.2](#42-wire-row-format-rle-styled-spans--semantic-color-table))
  - `head_anchor`, `tail_anchor`: boundary anchors of the slice
  - `has_more_before: bool`, `has_more_after: bool`
  - `live_start_seq: u64`.
  - `first_visual_row: u64`, `total_visual_rows: u64`: the scrollbar number of the page's first row and the rows of the whole terminal, both as `metrics` counts them. They are left out when the width is not counted yet and for an empty page. Only a `visual_row` target (or `metrics`) starts a count; any other fetch uses the counts that exist and never starts one, so a page does not cost a pass the viewer did not ask for.
  - `clamped: bool`: an anchor below `base_seq` (evicted) is clamped to the oldest retained row instead of failing, and this flag is set so the client can show "older output was removed"
- **What the live part contains** (Phase 2a): the rows of the primary active screen from the tracked ref (or, on a terminal restored after a restart, from its mark; the old screen above the mark is display only) down to the last row of the screen, **blank rows below the cursor included**. A client in `Follow` mode shows the bottom of the screen, so a `tail` with `scroll_up` counted from there only lands on the same text when the blank rows count too. `total_visual_rows` counts the same rows, or the scrollbar and `fetch` would disagree (`tests/history_metrics.rs` pages every row and compares).
- **Alternate screen**: while a program such as `vim` has the alternate screen up, the live part is empty. The primary screen underneath cannot be read, so the fetch ends at the last stored line and `live_start_seq` is the next sequence number.
- **Errors**: `not_found` (no such terminal), `machine_unknown`, `unavailable` (the terminal has no stored history, `history_disk_mb = 0`; or the files could not be read), `invalid_params`. A finished terminal is read from its stored history and its history is closed again after the call. The call runs on a blocking worker and holds `core.lock()` only to take its snapshot. There is no cancellation in 2a: a page reads at most 512 rows (about 1,025 lines), so it is short.

#### 3) `terminal.history.copy` (Cross-Page & Cross-Boundary Selection Copy)

- **Request**: `{ "terminal", "cols": u16, "start_anchor", "start_col": u16, "end_anchor", "end_col": u16 }`
- **Response**: `{ "text": String }`: plain text reconstructed across evicted frontend pages and across the disk/live-screen boundary, with soft wraps joined back into logical lines as in standard terminal copy.
- **Rules**: the end cell is included; a wide character is taken when either of its two columns is selected; an end before the start is swapped; a `sub_wrap` past the last row of a line means that row. Anchors outside what is stored are cut to what exists. The text is read in chunks of 256 lines, so a long selection never holds the core; one over 8 MB of text is `invalid_params` ("the selection is over 8 MB of text"). Errors are the same as `fetch`.

#### 4) History notifications (`events.subscribe`, opt-in)

- **Why opt-in**: `events.subscribe` is the stream of fact changes for every subscriber: `dgrn events`, agents and the remote mirror (`remote.rs:513` subscribes with empty params, so it hears the whole machine). Its `Filter` cannot select by event type, every event takes a number from the global `events.seq`, and a plain subscriber that falls 1,024 events behind (`PLAIN_QUEUE`) is reset with `missed`. A per-tick history event sent to everyone would drown those facts, so it is sent **only** to a subscription that asks.
- **Request**: `SubscribeParams` gets `history: bool` (default `false`), meant to be combined with `terminal`. Without `history: true` a subscriber never hears a `history` event, the mirror included.
- **Event**: `{ "type": "history", "terminal", "data": { "base_seq": u64, "live_start_seq": u64 } }`. The bounds do not depend on `cols`. The core looks at every open history every 250 ms and sends one event for each whose bounds moved since the last look: at most 4 a second for a terminal, within 250 ms of a change, and none while nothing moves. (A tick that came late is not made up for, so two events never follow each other closer than the beat.) A history seen for the first time, such as a new terminal's, counts as moved and is sent once. Only a terminal on this machine has one; the event is sent only to a subscriber whose selection (`terminal`, `children_of`, labels) covers the terminal. A `History`-mode viewer answers it with its own `terminal.history.metrics(cols, rows)`. Nothing is lost between a viewer's read and the next event: the bounds are looked at all the time, listeners or not, so anything that moved after a viewer's own read is later than the last look and is sent.
- **Remote terminals**: the mirror does not carry `history` events, so a viewer of a terminal on another machine polls `terminal.history.metrics` about every 500 ms while it is in `History` mode (`O(1)` on a warm width, and `live_start_seq` in the reply shows whether anything changed).
- Adding `history` to `SubscribeParams` changes the published schema: regenerate it (`DGRN_UPDATE_SCHEMA=1 cargo test -p dogr-backend --test m0`).

---

## 7. Disk Search Behavior Details (`terminal.history.search`)

`terminal.history.search` is a plain request/response call, **not** a stream. A `{ "channel" }` reply would end the request, so `$/cancelRequest` could no longer reach the scan, and `remote::forward_to` returns a single `Value`, so it cannot relay a remote stream (section [5.2](runtime.md#52-transport-and-cooperative-cancellation)). Each call scans at most a fixed budget and returns one page; the client chains pages with a stateless cursor.

- **Request**: `{ "terminal", "query": String, "cols"?: u16, "before"?: { "seq": u64, "byte_offset": u32 }, "limit"?: u32, "scan_lines"?: u64 }`
  - `cols`: the width the viewer shows the terminal at, at least 1 (`invalid_params` for 0). With it every match tells its wrapped row (`sub_wrap`) and, when that width is counted already, its scrollbar row (`visual_row`); without it neither is told. It never starts a count and never waits for one.
  - `query`: a literal substring, matched byte for byte except that ASCII letters compare case-insensitively. That is the rule of the frontend's local `ghostty_search_*` (`vendor/ghostty/include/ghostty/vt/search.h`), so a match found on screen and a match found on disk agree. No regex, no Unicode normalization, no case flag in v1; a match never spans two lines.
  - `before`: only matches strictly older than this position (order in item 3); absent means "start from the newest line".
  - `limit`: matches per page, default 200, at most 1,000. `limit: 0` is a **count call**: it returns no items and only counts what its scan sees.
  - `scan_lines`: the most lines the cursor may move in this call. The lines are counted from the one just older than the line `before` points into (without `before`, from the newest line) down to the line `next_before` points into; the line `before` points into is not counted, because an earlier call already counted it. At least 1: `0` is rejected as invalid params. Absent means no range of its own, only the scan budget (item 1). This is the search range, and its unit is the line: the server knows no pages, so the client picks the number (a fixed one, or a count it works out from its own page size). To search the newest part first, the client sends `scan_lines` with no `before`; when the user asks to search more, it sends the last `next_before` with a new `scan_lines`.
- **Response**: `{ "items": [{ "seq": u64, "byte_start": u32, "byte_end": u32, "preview": String, "preview_start": u32, "preview_end": u32, "sub_wrap"?: u32, "visual_row"?: u64 }], "found"?: u64, "next_before"?: { "seq": u64, "byte_offset": u32 }, "scanned_lines": u64, "done": bool }`
  - `items`: newest first, at most `limit`.
  - `found`: only on count calls: the number of matches this call's scan saw.
  - `done`: `true` only when the scan reached the oldest retained line, so no older match exists. A page with exactly `limit` items can be `done: true` (the server looks for one match more than `limit` to know). A page with `done: false` and fewer than `limit` items means the call used up its scan budget: call again with `next_before`.
  - `next_before`: the cursor to send as `before` to continue; absent when `done`.
  - `scanned_lines`: how many lines the cursor moved in this call, counted as `scan_lines` is (down to the oldest retained line when `done`). Lines the scan read past `next_before` are not counted: the next call reads them again, and counts them then. A call that stops short of the range it was given (the scan budget, or a page filled by `limit`) is continued with `next_before` and `scan_lines` minus the sum of the `scanned_lines` so far, so a range is the same size however many calls it takes. A reply that is not `done` and leaves nothing of the range is a finished window: the client shows "search more" and the next window starts at `next_before`.

1. **Live-First Reverse Chunked Scan with a Budget**:
   - Search starts from the **newest live active-screen lines** first, then scans the write buffer and `seg_*.text` segments backwards in chunks of 256 lines on a `spawn_blocking` worker; cancellation is asked before each chunk is read. It stops at the first of: `limit + 1` matches found when `limit > 0` (the extra one only proves `done` is `false`; `limit: 0` count calls do not stop on match count), the cursor has moved `scan_lines` lines (when given), `SCAN_BUDGET` of text scanned (a constant, 32 MiB: measured on a history of 80-byte lines, one call that finds nothing takes about 140 ms in a release build), or the oldest retained line reached. It always stops at a line boundary. Fresh bottom errors are in the first page, and a query that matches little in a 4 GiB history costs one budget per call, not the whole history. Matches inside the live region (`seq >= live_start_seq`) have volatile anchors (section [3.1](storage.md#31-primary-vs-alternate-screen-and-mutable-viewport-semantics)).
2. **Exact Match Coordinates for Wrapped Jumping**:
   - Each match carries `{ "seq": u64, "byte_start": u32, "byte_end": u32, "preview": String, "preview_start": u32, "preview_end": u32 }`. `byte_start..byte_end` are bytes of the line's text. `preview` is ready to show in a result list: the line's text from up to 40 characters before the match to up to 80 characters after it, cut at character boundaries and with `…` where the line goes on. `preview_start..preview_end` are the bytes of `preview` that hold the match, so the frontend draws the highlight without searching again. With `cols`, a match also carries `sub_wrap` and `visual_row`, each left out when it cannot be told exactly (below).
   - `sub_wrap`: the wrapped row of the line that holds `byte_start`, counted from 0 at the caller's `cols`: the `sub_wrap` of the match's anchor `{ seq, sub_wrap }`, so `fetch` `around` it shows the row. It is worked out from the rows libghostty lays the line out as (section [4.1](#41-anchor-definition)), walking the line's text along their cells, so a wide character that moves to the next row is counted in that row. It is left out when the terminal puts no cell for some character of the line (a lone combining mark, a zero-width space), because the walk could then name a wrong row.
   - `visual_row`: the match's row in the numbering of the scrollbar at `cols`, the same as `first_visual_row` of a `fetch` page: the rows before the line (`rows_before`) plus `sub_wrap`. It comes only when the width is already counted (`metrics` said `ok` for it; this is the rule of a `fetch` that is not around a scrollbar row), so search never stalls behind a count, and is left out with `sub_wrap`. Its cost is one read of each block of lines the page's matches sit in, not one per match. The frontend does not need it to jump: the exact `{ seq, byte_start, byte_end }` anchor and `sub_wrap` are enough.
   - The frontend renders exact `SearchSpan` highlights on visible rows from `byte_start..byte_end` without client-side re-matching.
3. **Stateless Paging, Order and Counting**:
   - **Order**: newest first: a higher `seq` comes first, and inside one line a higher `byte_start` comes first. The matches of a line are the non-overlapping occurrences found left to right from the start of the line, whatever the cursor is, and are then listed in reverse.
   - **Cursor**: `before = (seq, byte_offset)` selects the matches with `(seq, byte_start) < (before.seq, before.byte_offset)`. After a page filled by `limit`, `next_before` is `(seq, byte_start)` of its oldest item, so the rest of that same line follows on the next page without a gap or a repeat. After a budget stop, `next_before` is `(oldest scanned seq, 0)`: that line was scanned completely. Eviction clamps a cursor to the oldest retained line, and appended lines have larger `seq`, so a cursor stays valid while the user pages. The server keeps no search state and needs no TTL cleanup.
   - **Memory**: a response never holds more than `limit` items, so a high-frequency query (e.g., `"e"` matching 50,000 lines) stays bounded.
   - **Counting is the client's sum**: the total is the `items.length` of every page already fetched plus the `found` of count calls chained through `next_before`, starting from the first page's `next_before` (no count call is needed when the first page is `done`). The client stops at 10,000 and shows `10000+` (`FindLabel::Searching(total)` while it runs). Without that bound, every keystroke on a 4 GiB history would scan all of it just to print a number. Each count call is an independent budgeted scan, so the client can stop at any moment and the server holds no counting state. Within a window the count calls carry the window's remaining `scan_lines`, so the total covers only the lines the user has asked to search; "search more" opens the next window and the total grows by what that window finds.
4. **Immediate Cooperative Cancellation**:
   - Every keystroke sends `$/cancelRequest` for the call still in flight and drops the chain it belonged to (a reply of an older query generation is ignored). Because the call is an ordinary in-flight request, `Cancellation`, generalized to the history methods (section [5.2](runtime.md#52-transport-and-cooperative-cancellation)), stops the worker at the next chunk, so stale disk I/O ends within one chunk read. For a remote terminal the call already selects on `request_cancelled()`, and dropping it sends `$/cancelRequest` on the line (the `Asked` guard in `remote.rs`), so the scan on the remote host stops the same way.
