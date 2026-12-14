# dogr-backend: Frontend Contract, Phases and Open Questions

> Part of the [dogr-backend design](README.md). Sections [8](#8-dogr-desktop-interface-contract), [9](#9-phased-implementation-plan) and [10](#10-open-questions-and-non-goals).

---

## 8. `dogr-desktop` Interface Contract

Frontend changes are implemented and tracked in the `dogr-desktop` repository; this section only fixes the contract with the backend. Facts about `dogr-desktop` that this plan relies on, as of this revision: `HISTORY_LINES = 2000` and `on_focus(true, true) => OnFocus::Claim` in `dogr-app/src/attached_io.rs`; `take_size()` on click in `dogr-term/src/view.rs`; scrollbar math in `f32` in `dogr-term/src/scrollbar.rs`; local search through `ghostty_search_*` behind `dogr-app/src/find.rs`.

| Frontend area | Backend guarantees | Frontend must |
| --- | --- | --- |
| **Backend discovery**<br>`dogr-app` | The backend shares nothing with upstream `herdr-core`: command `dgrn` (binary `dogr-backend`), variables `DGRN_SOCKET`, `DGRN_SESSION` and `DGRN_TERMINAL_ID`, and socket, state and config under a `dogr-backend` folder. `TERM_PROGRAM=herdr`, OSC 7501 and the wire constants are unchanged | Look for `dgrn` / `dogr-backend`, never for `hc`, `HC_*` or a `herdr-core` folder, so a machine that has both attaches to the right one. The capability names `dogr-shell` and `dogr-hc` live in the `dogr-desktop` repository and are not renamed here; renaming `dogr-hc` is that repository's decision |
| **Capabilities**<br>`dogr-shell`, `dogr-hc` | `hello.features` advertises `paged_history`, `disk_search`, `explicit_size_claim`, evaluated against the **target** machine (as `size_control` is today) | Add the matching `Capability` values and typed methods (`history_metrics`, `history_fetch`, `history_copy`, `history_search`, `claim_size`); decode RLE rows; page searches with the stateless cursor, send `$/cancelRequest` for the call in flight, subscribe with `history: true` for local terminals, poll `metrics` for remote ones; fall back to local scrollback against an older `dogr-backend` that lacks these features |
| **Attach and focus**<br>`dogr-app` (`attached_io.rs`, `pump.rs`) | Negotiated viewers never gain the size by focus, click, scroll or non-leader resize (section [6.2](runtime.md#62-decoupled-focus-vs-explicit-controller-preemption-terminalclaim_size)) | Send `history: 0` when `paged_history` is negotiated; make focus forward `DEC 1004` only (`OnFocus::Tell`); drop the implicit `take_size()` on click; call `claim_size` only on typing or the explicit "Take control" action |
| **Term view**<br>`dogr-term` (`view.rs`, `vt.rs`, `paint.rs`) | Rows carry semantic colors (`Default` / `Ansi` / `Rgb`), optional `uc` underline color, links, `seq`, `sub_wrap` and `cells` (display cells used) | Reuse `paint.rs`; add a theme-aware span decoder (`palette16`, `minimum_contrast`); `Follow` renders the local VT; scrolling up calls `fetch(tail, scroll_up, scroll_cols)` to lock into `History`, which renders fetched slices with blank placeholders on uncached ranges and debounced (~30–50 ms), cancelled fetches; anchor selection plus `terminal.history.copy`; link detection (`links.rs`) over fetched rows |
| **Scrollbar**<br>`dogr-term/src/scrollbar.rs` | `u64` visual-row totals from `metrics` | Do the thumb/row math in `f64`, keeping coordinates `u64` (`f32` loses precision above about 16M rows) |
| **Find panel**<br>`dogr-app` (`find.rs`, `ui/find_area.rs`) | Matches carry `{ seq, byte_start, byte_end, preview }` plus optional `visual_row` when `cols` is warm and the segment index is resident; budgeted pages (`limit`, `done`) chained by the stateless `before` cursor; the total is the client's sum of `limit: 0` count calls, capped at 10,000 | Extend `SearchLine` with `anchor`, `byte_start`, `byte_end`, `visual_row: Option<u64>`; route `find_set` / `find_step` to the cancellable search; reuse `find::snippet` and `find::window`; clicking a match fetches `around` the exact anchor |

Kitty graphics keep working on the live screen; archiving them inside scrolled-off history is out of scope for v1.

---

## 9. Phased Implementation Plan

Each phase starts with the tests in its last column (the repository is test-first) and ends with `just check` passing. Every phase is a separate pull request to `master`.

| Phase | Deliverables | Tests written first |
| --- | --- | --- |
| **0. Sizing fixes** (independent, upstreamable) | `size_control` viewers keep the size on `attach` (when a leader exists), `viewer_focus` and non-leader `viewer_resize`; `terminal.claim_size`; `explicit_size_claim` in `FEATURES` | Focus and click from a non-leader leave the PTY size alone; typing by a non-leader claims it; `DEC 1004` is still forwarded; legacy attach (no `size_control`) behaves exactly as before |
| **1a. Extraction & storage** | `ghostty-vt` wrapper: tracked ref and cell/style/hyperlink/width readers (upstreamable); extractor with rules (a)–(e); write buffer and writer thread (flush triggers, overflow policy); `.idx` / `.text` / `.style`; unified view; non-blocking `terminal.read lines=N` (`spawn_blocking`); handover flush; `kept.rs` respawn hook; `Core::remove` and `CLONE_FORGETS` cleanup | A wrapped line is not committed until complete; 8 KiB of `\n` in one chunk leaves no gap; `RIS` and `CSI 3J` set flags and never rewrite disk; cursor-up rewrites inside the viewport are not committed; handover loses and duplicates 0 lines; `record_finish` with no screen (core restarted, holder gone) or called twice on a `lost` kept terminal flushes nothing and breaks nothing; `finish` of a kept terminal flushes its old lines and deletes the old `ckpt` before its screen is dropped, and the respawn then queues an epoch-start `ckpt` with the current `seq` and the placed ref (`ref_row` when `restore_screen` is on), resets `raw_offset`, keeps `seq` monotonic, and exports neither the `old.replay()` rows nor the banner a second time (with `restore_screen` on and off, also across a handover while the banner is still on screen); memory stays flat under a 100 MB burst; disk-full drops lines with `GAP_BEFORE` and never blocks the PTY; a 100 MB burst makes at most one write per file per 256 KiB batch; every flush trigger of section [3.3](storage.md#33-write-buffer-and-batched-writes) flushes and only the fsync ones fsync; lines in the buffer are served by `fetch` and `read` without holding `core.lock()` during disk I/O |
| **1b-i. Checkpoints** | Lightweight `O(screen + pending_rows)` `ckpt` (alt-screen primary caching with the payload-size rule, `Relay.held` offset adjustment); epoch-start `ckpt` queued ahead of every epoch's first batch; resize checkpoints captured at once and written ~100 ms after the last resize of a burst through one latest-wins slot per terminal, none on the alternate screen, none for `adopt().nudge()`; one Tokio sweep task owns the `Quiet` timer | A checkpoint during `alt_screen()` stays `O(screen + pending_rows)` with zero `snapshot()` calls; a resize inside the alternate screen writes no checkpoint and recovery still reflows the cached primary payload; a 60 Hz window drag writes one checkpoint per burst; a cadence checkpoint that lands inside a resize's 100 ms window is not overwritten by the older resize capture, and a resize followed at once by `finish`, `terminal.rm` or a kept respawn leaves no `ckpt` behind; `adopt().nudge()` triggers no checkpoint or fsync; the epoch-start `ckpt` is on disk before the first batch of its epoch; `Quiet` fires 2 to 2.5 s after output stops, with the writer thread never touching a screen |
| **1b-ii. Recovery & limits** | Crash recovery (`cut_back_to`, tracked ref placed before the resize, the "no `ckpt`" cases), the kept-respawn epoch protocol, rotation, per-terminal and global eviction, fsync policy, deferred unlink on Windows, `history_disk_mb` / `history_disk_total_mb`, `security.md` update | `kill -9` of the core at random points (mid-`Relay.held` escape sequence, across a resize, after all segments evicted, and at every step of a kept respawn: before and after `finish` deletes the old `ckpt`, before and after `SPAWN`, after the epoch-start `ckpt`; with `restore_screen` on also while the banner is still on screen, where the ref is recovered inside the active screen and nothing is exported twice): no gap and no duplicate when the checkpoint is inside the holder tail, `GAP_BEFORE` otherwise; history of the previous epoch survives a crash in the respawn window; "no `ckpt`, segments exist" never cuts back to `0`; torn `.idx` tail is truncated; eviction during an open read works on Windows |
| **2a. Fetch & copy** | `terminal.history.fetch` (`before`, `after`, `around` anchor, `tail` with `scroll_up` / `scroll_cols`) with RLE rows (`uc` underline color) and `clamped`; `terminal.history.copy`; `remote/route.rs`; schema regeneration | Seams between disk, write buffer and live screen show each row once; anchors survive eviction; SGR 58 underline colors round-trip; a `tail` fetch with `scroll_cols` different from `cols` lands on the same text (within one row at wide characters), and output printed during the call shifts it by at most that many rows; remote fallback against an older `dogr-backend` without `paged_history` (a test build with those features removed); finished-terminal reads |
| **2b. Metrics** | Per-segment in-RAM index (LRU by segment); `terminal.history.metrics` with the `building` state and its core-owned passes (at most 4 per terminal, idle cancel); the opt-in `history` notification on `events.subscribe` (schema regeneration); `around` by `visual_row` | Differential reflow test against libghostty at odd `cols` and `cols = 1` on mixed CJK/Emoji; cost targets from section [4.3](api.md#43-core-history-endpoints-terminalhistory) on 1M-line corpora; segment indexes evict past the global RAM cap (one 4 GiB terminal stays inside it) and rebuild lazily; a window dragged across 20 widths leaves at most 4 running passes per terminal and none about 5 s after the last ask; a subscriber without `history: true`, the remote mirror included, never receives a `history` event and its `missed` behavior is unchanged; a `History` viewer gets at most 4 events per second per terminal; a viewer of a remote terminal refreshes by polling; cold-path benchmark (rebuild one segment, and a new width over an evicted 4 GiB terminal) recorded here to settle the 64 MiB budget and `u16` `display_cols` |
| **3. Search** | `terminal.history.search` over the live screen, write buffer and reverse `seg_*.text` on blocking workers, cooperative cancellation (local, and remote through the existing `Asked` guard), exact `{seq, byte_start, byte_end}`, a per-call scan budget, stateless `before` paging, `limit: 0` count calls | No ANSI in results; fresh bottom lines are found at once; first hit in under a second on 100 MB; high-frequency queries stay memory-bounded (a page never exceeds `limit` items); every call returns within its scan budget; pages chained by `next_before` have no gap and no repeat, including several matches in one line and across a budget stop; a page of exactly `limit` matches that ends the history reports `done: true`; typing cancels the scan within one chunk, on a remote machine too (test) |
| **4. `dogr-desktop`** | Contract from section [8](#8-dogr-desktop-interface-contract) implemented in the `dogr-desktop` repository (including `dogr-term` `f64` scrollbar math) | Smooth blank-to-populated scrollbar drag; no flicker leaving `Follow` via `fetch(tail, scroll_up, scroll_cols)`, a non-controller lands on the same text, and output printed during the round trip shifts the viewport once by at most that many rows; a theme switch recolors history; non-controller scale/pan and explicit claim |

**Repository rules checklist** (`AGENTS.md`):

- New code goes into new files (`history/`, `api/history.rs`); `api.rs` (46.0 KB), `api/types.rs` (34.9 KB) and `server.rs` (34.1 KB) get no more than small hooks.
- Regenerate the schema (`DGRN_UPDATE_SCHEMA=1`) and the command docs (`sh scripts/docs.sh --write`; CI runs `--check`), run `just notices` for any new dependency, update `crates/dogr-backend/src/SKILL.md` and `CHANGELOG.md`.
- The focus change alters documented behavior for negotiated clients, so it needs the maintainer's agreement before it merges upstream.
- Phase 0 and the `ghostty-vt` wrapper changes are written to be upstreamable. Only history storage stays fork-only. This keeps the fork's footprint in shared files (`server.rs`, `viewers.rs`, `runtime.rs`, `runtime/holders.rs`, `api.rs`, `remote/route.rs`) small, so the upstream sync below stays cheap. A patch meant for upstream is made on a branch cut from `upstream/master` (upstream names; `ghostty-vt` is not renamed at all) and brought into master through `scripts/rebrand.py --filter`.

**Upstream sync** (`scripts/rebrand.py`; remote `upstream` is `herdrdev/herdr-core`; last upstream commit in master: `2df14d7`). The rename touches 171 files, so a plain `git merge upstream/master` would conflict on every hunk near a renamed string. Instead a local branch `rebrand` holds only the mechanical output of the script for successive upstream commits, and `master` merges that branch. The merge base is then the previous rebranded upstream tree, so only genuine upstream changes show up, already renamed. (Checked on a clone with a simulated upstream commit: two files changed, no conflict.) The script exists only on `master`, so each block starts by copying the current one out; never reuse an old copy.

Once, when upstream first moves past `2df14d7`:

```sh
git show master:scripts/rebrand.py > /tmp/rebrand.py
git fetch upstream
git switch -c rebrand 2df14d7
python3 /tmp/rebrand.py && cargo fmt --all && git add -u && git commit -m "chore(rebrand): upstream 2df14d7"
git switch master && git merge -s ours rebrand -m "chore(rebrand): record rebranded upstream 2df14d7 as merge base"
```

Every sync:

```sh
git show master:scripts/rebrand.py > /tmp/rebrand.py
git fetch upstream
git switch rebrand
git read-tree -u --reset upstream/master   # working tree = pristine upstream
python3 /tmp/rebrand.py && cargo fmt --all && git add -u && git commit -m "chore(rebrand): upstream <short sha>"
git switch master && git merge rebrand
```

`git add -u` is enough: `read-tree` and the script's `git mv` already staged every add, delete and move, and the script edits only tracked files, so stray untracked files never reach `rebrand`. Then regenerate the schema and the command docs, and run `just check`. Rules:

- If the script stops with `... is left over from an earlier checkout`, the folder holds only untracked files that the switch could not remove (on macOS usually `.DS_Store`). Delete that folder and run again; the script refuses to go on, because it would otherwise rewrite the old folder in place.
- Hand decisions (no default release service, identifier-only macOS signature, the coexistence test) go into normal commits on `master`, never into `rebrand`; a conflict left after the merge means upstream changed a line this fork also changed by hand.
- A new rule in the script shows up in the next sync as ordinary changes; review them like any other diff.
- Update the "last upstream commit" above after every sync. If `Cargo.lock` conflicts, resolve it, then let cargo refresh it.

---

## 10. Open Questions and Non-Goals

**Open questions**

| # | Question | Needed before |
| --- | --- | --- |
| 1 | Non-controller Follow mode: show the controller's grid scaled or panned (current plan), or push a server-rendered live tail at the viewer's own `cols`? The second removes the seam jump but adds a streaming API. It would also remove the one-time shift and one-row tolerance of the `Follow` to `History` seam (section [6.1](runtime.md#61-hybrid-live-stream-follow-and-unified-history-history)); the other way to be exact is a `seq` stamp in the raw attach stream | Phase 4 |
| 2 | Search semantics: literal or regex, case rules, Unicode normalization. They must match the frontend's local `ghostty_search_*` behavior | Phase 3 |
| 3 | Checkpoint cost: is the lightweight `O(screen + pending_rows)` checkpoint small enough at a 256 KiB cadence for 50 busy terminals? If not, lengthen the holder tail or lower the cadence | Phase 1b-i |
| 4 | Defaults for `history_disk_mb` / `history_disk_total_mb` and the global metrics-index RAM cap (proposed 64 MiB), and whether history is on by default for plain `dgrn` users | Phase 1b-ii / 2b |
| 5 | Should legacy `dgrn attach history:N` and finished `terminal.read` (currently capped at `FINISHED_LINES = 1000`) read beyond their existing caps through the unified view? | Phase 2a |
| 6 | Store OSC 133 prompt marks as line flags for jump-to-prompt? | after v1 |
| 7 | Flush constants (256 KiB or 4096 lines per batch, 2 s quiet, 8 MiB buffer cap) are proposals, not measurements. The 256 KiB batch size is tied to the checkpoint cadence, so tune them together | Phase 1a |

**Non-goals**: persisting alternate-screen content; archiving Kitty graphics in history; byte-exact replay of old output; syncing history between machines; protection against disk tampering or bit rot.
