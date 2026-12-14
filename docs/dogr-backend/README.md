# dogr-backend Architecture and Migration Plan

> Status: Revised design proposal, rev 8: plain paged search (cancellable locally and remotely), kept respawn after `record_finish` with the tracked ref inside the active screen, a finish hook that tolerates a missing screen, latest-wins resize checkpoints, core-owned metrics passes, and opt-in history notifications (based on the `mithyer/dogr-backend` fork, targeting `dogr-desktop` and multi-frontend workflows)
>
> Naming: "dogr-backend" is the product name of this fork. The crate and binary are `dogr-backend`, the command is `dgrn` (upstream: `herdr-core` / `hc`). It shares nothing with an installed `herdr-core`: own `DGRN_*` variables, own `dogr-backend` state, config, socket and service names, so both run on one machine.

This document specifies the architectural transition from upstream `herdr-core` to `dogr-backend`: storage and VT extraction, batched disk writes, checkpointed crash recovery, exact wide-character reflow metrics, anchor-based pagination with RLE styled encoding, decoupled multi-viewer sizing, remote/concurrency boundaries, disk-backed search, and the `dogr-desktop` interface contract. Section [9](rollout.md#9-phased-implementation-plan) orders the work, section [10](rollout.md#10-open-questions-and-non-goals) lists what is still undecided.

---

## Reading Map

The design is split by topic. Section numbers are global: the same number points at the same text from every file.

| File | Sections | Read it for |
| --- | --- | --- |
| [README.md](README.md) | 1, 2 | Why, goals, the overall architecture and who owns what |
| [storage.md](storage.md) | 3 | VT extraction, on-disk layout, the write buffer and batched writes, crash recovery, limits |
| [api.md](api.md) | 4, 7 | Anchors, the RLE wire format, `terminal.history.*` endpoints, disk search |
| [runtime.md](runtime.md) | 5, 6 | Lock discipline, transport and cancellation, remote routing, non-preemptive attach and sizing |
| [rollout.md](rollout.md) | 8, 9, 10 | The `dogr-desktop` contract, the phased plan, open questions |

---

## 1. Background and Goals

### 1.1 Current Limitations in `dogr-backend` (before this plan) and `dogr-desktop`

| Dimension | Current Implementation | Limitations |
| --- | --- | --- |
| **Content storage** | `holder` keeps a 1 MiB circular tail buffer `Term.tail` (`crates/dogr-backend/src/holder.rs`); `core` holds an in-memory `libghostty-vt` screen in `State.screens` capped by default at 5 MiB (`history_mb`), persisting `<state>/screens/<addr>.snap` only on exit or handover (`crates/dogr-backend/src/runtime.rs`) | Scrollback older than 5 MiB is evicted and lost; history cannot serve as a durable, searchable archive |
| **Fetching and display** | `dogr-desktop` hardcodes `HISTORY_LINES = 2000` in `terminal.attach` (`crates/dogr-app/src/attached_io.rs`) and maintains a second local `libghostty-vt` in `dogr-term` capped at 10,000 lines / 10 MB (`crates/dogr-term/src/vt.rs`) | Output prior to the latest 2,000 lines cannot be viewed on attach or reconnect; clients duplicate scrollback memory |
| **Multi-viewer sizing** | `dogr-backend` already supports `size_control` / `leads` (`crates/dogr-backend/src/viewers.rs`), but `attach`, `viewer_input`, `viewer_resize`, and `viewer_focus` all call `apply_size()` to take leadership; on the desktop side, `on_focus(true, true)` returns `OnFocus::Claim` (`attached_io.rs`) and clicking the screen calls `take_size()` (`crates/dogr-term/src/view.rs`) | Focusing a pane, clicking to select text, or dragging a scrollbar steals the shared PTY grid and triggers `SIGWINCH` reflows on other windows/devices |
| **Scrolling and search** | Scrollbar metrics and text search depend on the frontend's local in-memory `libghostty-vt` (`crates/dogr-term/src/view.rs`, `crates/dogr-app/src/find.rs`) | Prevents sparse virtualized scrollbar jumping with async loading and full-history disk search |

### 1.2 Target Architecture Goals

1. **Durable disk-backed history**: `dogr-backend` persists finalized primary-screen lines in rotating on-disk segments, collected in a RAM write buffer and written in batches, surviving backend restarts and outliving process exit until removed or pruned.
2. **Exact per-viewer reflow and scroll metrics**: `dogr-backend` computes exact wrapped visual row counts (including CJK/Emoji wide characters) for each viewer's `cols` from an in-RAM index, without disk reads and without reading line payloads.
3. **Anchor-based pagination with theme-preserving RLE spans**: History slices return immutable logical anchors and run-length-encoded (RLE) styled spans with semantic colors so payloads stay compact and frontends keep independent themes.
4. **Seamless live/history boundary**: `terminal.attach` remains non-preemptive and raw-byte-compatible for live viewing, while all `terminal.history.*` queries present one unified view over immutable disk segments plus the live active screen.
5. **Decoupled focus and explicit PTY controller preemption**: Focusing, scrolling, or selecting text never steals PTY dimensions (while preserving `DEC 1004` focus reporting); interactive control is claimed explicitly by typing or by a `CLAIM` frame (wire kind 8) on the attach channel.
6. **Virtualized async rendering and disk search**: Dragging into uncached ranges paints blank placeholders immediately, debounces/cancels stale fetches, and searches both live output and the on-disk text backwards with drift-free jumping.
7. **Fork isolation and backwards compatibility**: New capabilities live in an isolated `crates/dogr-backend/src/history/` module, follow `dogr-backend`'s `terminal.*` RPC conventions, forward cleanly across remote SSH/P2P hops, and stay opt-in behind `hello.features` so CLI `dgrn attach` and older `dogr-backend` builds without history continue working unchanged. Upstream `herdr-core` is a separate product that shares nothing with this one: over SSH a `dgrn` core dials only `dogr-backend`, and over the network transport it may still reach upstream peers because the wire constants are unchanged, but that is neither tested nor promised.
8. **Bounded and switchable**: history has per-terminal and global disk limits and can be turned off (`history_disk_mb = 0`); a slow or full disk degrades history with an explicit gap marker and never blocks live terminals (sections [3.6](storage.md#36-limits-and-privacy) and [5.1](runtime.md#51-single-threaded-runtime-and-lock-discipline)).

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
        │  2. History engine (crates/dogr-backend/src/history/)             │
        │     ├─ write buffer      lines batched in RAM, written in bulk  │
        │     ├─ ckpt              crash recovery point (offset + screen) │
        │     ├─ seg_<seq>.text    plain UTF-8 logical lines              │
        │     ├─ seg_<seq>.style   style runs, links, cell widths         │
        │     └─ seg_<seq>.idx     fixed-width index (commit log)         │
        │  3. Per-segment metrics index (LRU, RAM cap): cols + wide bits  │
        │  4. Unified view = [disk] + [write buffer] + [live screen]      │
        │  5. RPC (terminal.* namespace)                                  │
        │     ├─ terminal.attach           raw live stream (Follow)       │
        │     ├─ terminal.history.metrics  exact total_visual_rows        │
        │     ├─ terminal.history.fetch    RLE styled page slices         │
        │     ├─ terminal.history.copy     cross-page / live copy         │
        │     ├─ terminal.history.search   cancellable paged search       │
        │     └─ attach CLAIM frame        explicit PTY controller        │
        └────────────┬──────────────────────────────┬─────────────────────┘
                     │ per-viewer reflow & RLE      │ paged matches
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
| **PTY ownership & crash isolation** | `holder` (reused) | Keep the dual-process model of `crates/dogr-backend/src/holder.rs` so child programs survive backend restarts and upgrades |
| **VT extraction & segmented persistence** | **`dogr-backend`** (`src/history/`) | Keep the active screen mutable in `libghostty-vt`; export complete logical lines once they are fully in scrollback; batch the encoded lines in a RAM write buffer; a dedicated writer thread writes them to rotating segments and checkpoints |
| **Unified anchor & pagination API** | **`dogr-backend`** | Serve `before`, `after`, `around` and `tail` slices across disk segments, the write buffer and the live screen; encode styled spans with semantic colors |
| **Exact scroll metrics** | **`dogr-backend`** (compute)<br>**`dogr-desktop`** (draw) | Backend keeps a per-segment in-RAM index (`display_cols`, wide-cell bitmaps; LRU by segment under a global RAM cap) and per-`cols` prefix sums; frontend `scrollbar.rs` maps `u64` rows to thumb geometry in `f64` |
| **Multi-viewer sizing & preemption** | **`dogr-backend`** (arbitrate)<br>**`dogr-desktop`** (adapt & claim) | Decouple focus (`DEC 1004`) from size ownership; change the PTY size only on typing or an explicit `CLAIM` frame, and only for viewers that attach with `explicit_size_claim`; non-controllers show the controller's grid scaled or panned in Follow mode |
| **Virtualized viewport & async painting** | **`dogr-desktop`** (`dogr-term`) | Render the live screen in `Follow` mode; keep a sparse anchor-indexed page cache, blank placeholders, anchor selection and link detection in `History` mode |
| **Disk search, previews & jumping** | **`dogr-backend`** (search)<br>**`dogr-desktop`** (UI) | Search the live screen and `seg_*.text` backwards on blocking workers with cooperative cancellation; return bounded pages of previews with exact `{seq, byte_start, byte_end}` |
