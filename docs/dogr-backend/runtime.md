# dogr-backend: Concurrency, Transport and Sizing

> Part of the [dogr-backend design](README.md). Sections [5](#5-concurrency-transport-remote-routing-and-compatibility) and [6](#6-non-preemptive-attach-and-multi-frontend-sizing-policy).

---

## 5. Concurrency, Transport, Remote Routing, and Compatibility

### 5.1 Single-Threaded Runtime and Lock Discipline

`dogr-backend` runs a single-threaded Tokio executor (`Builder::new_current_thread()` in `crates/dogr-backend/src/server.rs:88`) and one **dedicated blocking OS thread per holder** (`read_holder` in `crates/dogr-backend/src/runtime/holders.rs`), both synchronizing through the global `Core::state` mutex. The holder process reads the PTY (`holder.rs`), sends raw frames to `read_holder`, and `read_holder` acquires `core.lock()` to call `output()` (`crates/dogr-backend/src/viewers.rs`). History must not stall either side:

- **Extraction runs inside the same lock hold as feeding the screen, with bounded work**: `output()` loops over `bytes.chunks(S)` (section [3.1](storage.md#31-primary-vs-alternate-screen-and-mutable-viewport-semantics)), feeding `Relay` (`feed` or one-shot `feed_to_ground`) and running the extractor after each slice. Checkpoints are checked only at complete `OUTPUT` frame boundaries. Extraction only appends encoded lines to the open batch in memory and, when a batch is sealed (section [3.3](storage.md#33-write-buffer-and-batched-writes)), hands it to the writer by a non-blocking channel send.
- **Never perform disk I/O, reflow, metrics passes or search while holding `core.lock()` or on the executor thread.** Under the lock, only clone `Arc<SegmentHandle>` values, take a snapshot of the small active-screen tail and of the write buffer (a copy of the open batch plus `Arc` clones of the sealed ones), drop the lock, then dispatch with `tokio::task::spawn_blocking`.
- **The writer is one dedicated thread per core.** It owns every write to the history files, and batches them as described in section [3.3](storage.md#33-write-buffer-and-batched-writes). It does not own the 2 s `Quiet` timer: a single per-core Tokio sweep task (tick about 500 ms) finds terminals that went quiet, takes `core.lock()` briefly to capture their checkpoint, and queues the flush and checkpoint on the writer (the writer has no access to screens, and `read_holder` blocks on its socket and must not deal with timers). The writer follows the overflow policy of section [3.6](storage.md#36-limits-and-privacy). The core never waits for it, and readers see the write buffer through a shared handle.

### 5.2 Transport and Cooperative Cancellation

- **No new channels for history calls**: every `terminal.history.*` method is a plain request/response on channel 0 (`MAX_CONTROL = 64 MiB` disconnects overflowed clients, `wire.rs:32`; a response is bounded by `limit`). Search is **paged, not streamed** (section [7](api.md#7-disk-search-behavior-details-terminalhistorysearch)). Two facts rule a stream out: a `{ "channel" }` reply ends the request, and `request_cancelled()` (`server.rs:49`) and `$/cancelRequest` only work while the request is in flight; and `remote::forward_to` (`remote/route.rs:446`) returns one `Value`, while only `terminal.attach` (`remote/viewers.rs`) and the `events.subscribe` mirror (`remote.rs:513`) can relay a remote stream. A third relay would be new code in shared files for no gain.
  - **Incremental history/metric notifications use `events.subscribe`, opt-in**: a subscription with `history: true` gets coalesced `history` events carrying width-independent bounds `{ base_seq, live_start_seq }` (section [4.3](api.md#43-core-history-endpoints-terminalhistory), item 4), never channel 0, and with zero changes to the `attach` wire protocol. Viewers scrolled into `History` mode refresh their own `terminal.history.metrics(cols, rows)` (`O(1)` ~1 ms on a warm width) upon receiving one. Remote terminals poll instead, because the remote mirror subscribes without `history`.
- **Cooperative cancellation reuses `Cancellation`** (`server.rs:20-35`, with its `watch` channel and `request_cancelled()`), not a second flag type. `Inflight::spawn` only knows two cases today: the `Pending::Abort` method allowlist (`machine.exec`, `terminal.put`, `terminal.wait`, ...) and `Cancellation::for_request` (`terminal.send`, `terminal.run --wait`). `AbortHandle::abort()` cannot interrupt a blocking disk loop, so `terminal.history.metrics`, `fetch` and `search` join the `Cooperative` case: `for_request` is generalized to them (with `send: false`, so `check_cancelled` is unaffected), and blocking workers poll the receiver at every chunk or block boundary. The one exception is the `"building"` metrics pass, which outlives its request and is owned by the core (section [4.3](api.md#43-core-history-endpoints-terminalhistory)).

### 5.3 Remote Machines (SSH / P2P) and Backwards Compatibility

- **Remote routing**: Add `terminal.history.metrics`, `terminal.history.fetch`, `terminal.history.copy`, `terminal.history.search`, and `terminal.claim_size` to `ON_A_TERMINAL` in `crates/dogr-backend/src/remote/route.rs`.
- **Remote cancellation already works for plain calls**: a remote-routed call selects on `request_cancelled()` (`remote.rs:175`, `remote/route.rs:394`), and dropping it drops the `Asked` guard, which sends `$/cancelRequest` to the other machine. Making the history methods `Cooperative` is therefore enough for typing in a remote terminal's Find panel to stop the disk scan on the remote host; Phase 3 adds a test for it instead of new forwarding code.
- **Per-target capability negotiation**:
  - Advertise new capabilities in `FEATURES` (`crates/dogr-backend/src/api/features.rs`), e.g., `"paged_history"`, `"disk_search"`, `"explicit_size_claim"`.
  - Keep `terminal.attach` 100% backwards-compatible by default for CLI `dgrn attach` and existing agents; enable non-preemptive / zero-scrollback attach behavior via opt-in `AttachParams` flags.
  - For remote terminals (`box/t7`), negotiate capabilities against the **target machine's** `hello.features` (just as `remote/viewers.rs` negotiates `size_control`), falling back gracefully to legacy local scrollback when connected to an older `dogr-backend` that lacks them. Upstream `herdr-core` is a separate product (goal 7 in [README](README.md)): over SSH a `dgrn` core dials only `dogr-backend` (`machines.rs`), so this fallback is tested against older `dogr-backend` builds, not against upstream.

---

## 6. Non-Preemptive `attach` and Multi-Frontend Sizing Policy

### 6.1 Hybrid Live Stream (`Follow`) and Unified History (`History`)

- `dogr-backend`'s live VT and history writer run continuously regardless of attached viewers; slow, disconnected or reconnecting viewers never alter or truncate history.
- **`Follow` mode (live bottom)**: `terminal.attach` keeps streaming raw PTY bytes so `dogr-term`'s local `libghostty-vt` preserves alternate screens, Kitty graphics, key/mouse encoders, IME cursor placement and `DEC 2026` synchronized output. When `paged_history` is negotiated, `dogr-desktop` attaches with `history: 0` and a minimal local scrollback.
  - **The local VT in Follow mode always has the PTY grid size, on the primary screen as well as the alternate screen.** Raw bytes contain relative cursor motion that is only correct at that size, so a 60-column window cannot run a 60-column VT on a 140-column PTY.
  - The controller shows the grid 1:1. A non-controller shows the controller's grid **scaled or horizontally panned, read-only for mouse coordinates**, with a one-click "Take control" that claims the size and snaps to 1:1.
- **`History` mode (scrolled up by at least one row)**: the viewer locks onto a `(seq, sub_wrap)` anchor and renders only from `terminal.history.fetch`, which already includes the live screen tail, so there is no duplicate or missing row across the live/disk seam. Here every viewer uses **its own `cols`** and the backend reflows.
- **The seam when leaving `Follow`.** Because the raw PTY stream in `Follow` mode carries no `seq` numbers, when a viewer wheels up `k` rows from the bottom it calls `terminal.history.fetch({ target: { tail: true, scroll_up: k, scroll_cols: pty_cols }, cols: viewer_cols, rows: viewer_rows })`. The `k` rows were counted by the local VT, which always has the PTY grid (see above), so the server counts `scroll_up` at `scroll_cols = pty_cols`, then re-expresses the resulting position at the viewer's own `cols` by cell offset inside the logical line (section [4.3](api.md#43-core-history-endpoints-terminalhistory)). A non-controller therefore lands on the same text, give or take one row at wide characters. The returned `head_anchor` / `tail_anchor` lock the viewer into `History` mode at its own `cols` with no in-band markers needed on the attach stream. Returning to the bottom resumes `Follow`.
  - **Known tolerance**: `scroll_up` is relative to the tail at the moment the server answers. If the program prints `d` more rows during the round trip, the viewport lands `d` rows lower than where the user stopped, once; after that the anchor is fixed and nothing moves. The client keeps rendering `Follow` until the response arrives, so there is no blank frame. An exact seam would need a `seq` stamp inside the raw attach stream, which stays unmodified in v1 (open question [1](rollout.md#10-open-questions-and-non-goals)).
- Not in v1: a server-rendered live tail at the viewer's own `cols` for non-controllers (section [10](rollout.md#10-open-questions-and-non-goals)).

### 6.2 Decoupled Focus vs. Explicit Controller Preemption (`terminal.claim_size`)

1. **History viewing (zero preemption)**:
   - Every frontend passes its own `(cols, rows)` to `terminal.history.metrics` and `terminal.history.fetch`. Wide panes (140 cols), narrow splits (60 cols), and mobile views (45 cols) browse history concurrently without disturbing each other. This independence is for `History` mode only; `Follow` mode always shows the PTY grid (section [6.1](#61-hybrid-live-stream-follow-and-unified-history-history)).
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
