# dogr-backend

If AGENTS.local.md exists, read it too: the maintainer's local rules.

`dogr-backend` (alias `dgrn`) is a terminal runtime for coding agents: it runs
programs in terminals, keeps them alive, relays raw bytes to any viewer,
reads status from OSC 7501, and lets agents start, talk to, read, wait on and
get notified by other agents. It draws nothing.

Read the code. This file only holds what reading won't tell you: the rules,
the traps, and the handful of decisions that look arbitrary until you know
why.

`mithyer` maintains this fork; Can (`ogulcancelik`) maintains upstream
herdr-core. The code is authoritative; ask the maintainer about conflicting
requirements.

This is the `mithyer/dogr-backend` fork of
[herdrdev/herdr-core](https://github.com/herdrdev/herdr-core) (binary `herdr-core`,
command `hc`). It runs beside an installed herdr-core, so it shares nothing
with it: environment variables are `DGRN_*`, folders, sockets, service and
launchd names are `dogr-backend` / `dgrn`. Never add an `HC_*` variable or a
`herdr-core` / `hc` path or label. The wire protocol with Herdr peers and its
cloud (ALPN, invite and header names, `*.herdr.dev` hosts) keeps its old names
on purpose. `dgrn update` and the installers default to the fork's own GitHub
releases page, `https://github.com/mithyer/dogr-backend/releases`
(`DEFAULT_URL` in `crates/dogr-backend/src/releases.rs`, repeated in
`distribution/install.sh` and `install.ps1`; a test keeps the three equal).
`DGRN_RELEASES_URL` points elsewhere. Never make the upstream service the
default: it would install herdr-core over this program.
To take upstream changes, do not `git merge upstream/master`: follow
"Taking upstream changes" below. `scripts/rebrand.py` only renames; every other
decision is a normal commit on master.

Versions are `<herdr-core version>-d<build>`, such as `0.1.23-d5`. The part
before `-d` is the upstream release this tree is based on. The build number is
ours: it only goes up and never restarts when that part changes
(`0.1.23-d5`, then `0.1.24-d6`), so `d<n>` alone orders builds: `older()` in
`crates/dogr-backend/src/cli/update.rs` compares it first, and a build without
one counts as 0. Release with `just release-prepare 0.1.23-d5` (no `v`).
When an upstream sync conflicts on `version` in `crates/dogr-backend/Cargo.toml`,
keep the new prefix and the next build number. macOS wants `CFBundleVersion` to be
digits and periods only, so `-d5` becomes `.5` there (`0.1.23.5`) while
`CFBundleShortVersionString` keeps `0.1.23-d5`: `scripts/mac-bundle` and
`crates/dogr-backend/build.rs` both do it, `distribution/macos-Info.plist` has
the two placeholders. Apple's notary service has not been tried with it (Ghostty,
vendored here, notarizes with a non-numeric short version).

A release is a `v<version>` tag pushed by the repository owner (`release.yml`).
It builds five targets, then `publish` makes a GitHub release of that tag: the
archives, `manifest.json` and the two installers are its files, created as a
draft and published last (`gh release create --draft`, then `gh release edit
--draft=false --latest`), so `latest` never points at half a release. Nothing
else is needed to publish: no R2, no Azure, no variables. Windows builds are not
signed. The macOS build step needs the `release` environment's secrets
(`APPLE_CERTIFICATE_P12`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_API_KEY`,
`APPLE_API_KEY_ID`, `APPLE_API_ISSUER`); until they are set a tag fails there,
on purpose: a tag never falls back to the ad-hoc signature, so no release goes
out that macOS would not trust. Builds without a tag (`workflow_dispatch`) sign
ad-hoc and publish nothing.

Every macOS job of `ci.yml` and `release.yml` runs on `macos-26` (maintainer's
decision, 2026-12-25). On `macos-15` a job often ends without a single step and
with "The job was not acquired by Runner of type hosted": that is GitHub's
capacity, not a failure of the code, so `gh run rerun <run> --failed` is enough.
Keep `macos-26` when an upstream sync brings another runner. After changing a
runner, try `gh workflow run release.yml --ref master` before pushing a tag.

The macOS packages can be built on the maintainer's Mac instead:
`just release-publish <version> local` (`scripts/release-local`,
`distribution/macos-signing.md`). CI must still be green. It turns `release.yml`
off while it pushes the tag, because that tag would start a second release, and on
again at the end; if it was killed in between, run `gh workflow enable release.yml`.
Both ways make the GitHub release with `scripts/github-release`: change it there.

`dgrn --skill` prints the manual in `crates/dogr-backend/src/SKILL.md`. The
installable skill is the short stub in `skills/dogr-backend/SKILL.md`: it says
when to use dgrn and points to `dgrn --skill`, so it rarely changes.
Keep the manual current when changing agent-facing behavior.

## The rule

Core is a runtime, not a multiplexer. If a feature only makes sense with a
layout or a workspace to return to, it does not belong here.

## Rules that aren't in the code

- Fresh code. Do not copy from Herdr 1
  ([herdrdev/herdr](https://github.com/herdrdev/herdr)). Read it for ideas,
  lessons and edge cases.
- libghostty-vt comes from upstream Ghostty at a `vt-*` release tag (now
  `vt-1.1.0`), not Herdr's vendored copy. The Zig version must match its
  `minimum_zig_version` (README, CONTRIBUTING and CI pin it).
- Status comes only from OSC 7501. No screen detection, no agent registry,
  no vendor-specific logic. This is the one most likely to be helpfully
  added; don't.
- Every action reports what was observed, never what was assumed.
- One API; the CLI is one call per command. The schema is generated from one
  method table, so params and results in `api/types.rs` are also CLI args and
  the published schema. Change them and regenerate:
  `DGRN_UPDATE_SCHEMA=1 cargo test -p dogr-backend --test m0`.
- Lean, KISS, always. Fewer lines, fewer files, fewer dependencies. No
  abstraction before a second real caller, no config for things nobody asked
  to configure.
- Deciding code stays separate from IO, so it tests without processes.
- Gate per OS only where the OS really behaves differently, and keep it in
  `platform/` (`unix.rs`, `windows.rs`) behind one interface: shared code
  calls `platform::…` and has no `#[cfg]` of its own. A platform quirk gets
  a test on its platform, and other platforms keep their behavior.
- TDD. A test first for every required documented behavior. One good test per
  behavior, not five checking the same thing. A few end-to-end tests with real
  PTYs beat many mocks. The suite runs in seconds; keep it that way.
- Do not change documented behavior silently. Behavior changes need maintainer
  agreement.
- Aim for source files under ~32 KB, hard cap 48 KB because read tools stop
  near 50. Split along a real seam when you next touch one that's over.

## Traps

- Tests and smokes run in isolated sessions (`DGRN_SESSION`) with scratch XDG
  paths under `/var/tmp`. Never touch the machine's real core, Herdr, or its
  running agents. Clean up scratch data.
- On macOS a core (or any program it keeps alive) started with its working
  directory inside `~/Documents`, `~/Desktop` or `~/Downloads` makes macOS ask
  "dogr-backend would like to access files in your Documents folder", and asks
  again for every rebuilt binary. Tests avoid it: `Session::program` in
  `crates/dogr-backend/tests/common/mod.rs` runs everything in `<root>/work`.
  Keep that, and start any hand-run core from `/var/tmp` or your home folder.
- The core answers every caller on one thread. A call that can wait on the disk or on that macOS question (the
  core's own folder, `getcwd`, is one) goes through `api::blocking`, as `exec::folder_off_runtime` does, so it holds
  up only its own caller. A core started from a protected folder once stopped answering everything at the first
  `terminal.run` that named no folder.
- The same macOS question comes for a removable or network volume, and for a
  protected folder, when the binary lives there (a build on an external disk):
  every rebuild is a new program to macOS, because a plain build is signed
  ad-hoc and that signature is the hash of the content. On a Mac, sign the
  development core with one local certificate: once, `eval "$(scripts/dev-sign-setup)"`
  (it makes the `dgrn-dev` certificate in a keychain of its own and prints the
  two `export` lines), then keep those two variables set whenever you run
  `cargo` or `just`. `scripts/dev-link` then signs only the core binary, with
  the fixed identifier `dev.dogr.backend`, so macOS asks once and remembers
  across rebuilds. Without the variables nothing changes: CI and releases
  never use it (`scripts/mac-sign` does that). Switching it on or off rebuilds
  everything once, and the first run after switching asks once more.
- How that question looks in a test run (seen 2026-12-17, macOS 27, build on an external disk): every test that starts
  a core fails after 25 s with `launchd startup failed ... no detach connection within 10 s ... state = running`
  and `no holder: holder did not start within 15 s`. Nothing is wrong in the code: the detached core waits in dyld,
  before `main`, for an answer about opening its own binary (`sample <pid>` shows `dyld4::open`), and nobody sees the
  question. `master` fails the same way. To run the tests without answering anything, build them onto the internal
  disk for that run: `CARGO_TARGET_DIR=/tmp/dogr-bk-target cargo test --locked -p dogr-backend` (all 53 test targets
  passed: 944 tests, 5 ignored, about 320 s of test time; `foreground` took 2.3 s there and failed after 27 s on the
  external disk). The `dgrn-dev` signing above is the lasting fix for a build kept on the external disk.
- A macOS update moves the old, still-running core out of `active/` into `versions/slot-N` (`macos_bundle.rs`:
  `free_slot`, `record_slot_version`). The slot names are fixed on purpose: macOS keeps its Local Network
  permission per executable path (log lines of `nehelper`: `Found new path ... allowing a new prompt`, then `Local
  network preference not yet set, prompting`), so a random slot name made every update ask again. A path that
  already has a permission is allowed again silently after a new build, whatever its UUID (checked 2026-12-18 with
  a throw-away signed app: both the old moved process and the new one stayed allowed). The slot's `version` file says
  which release it holds; it is written after the swap, because the slot then holds the previous app. Never go back
  to random slot names, and never overwrite a running core's bundle in place: an old process whose file was replaced
  loses its permission and gets `No route to host` until it restarts.
- Every build signed as `dev.dogr.backend` has the same executable UUID per architecture: `scripts/mac-uuid` sets it
  just before the signature, from `scripts/mac-sign` and `scripts/dev-link`. macOS allows the local network by UUID but
  caches it by identifier alone, so an old copy in `versions/slot-N` with another UUID took the place of the installed
  one each time macOS rebuilt its rules (a Wi-Fi drop is enough), and terminals got `No route to host` until macOS
  corrected itself. In the log that is `nehelper`: `Received UUID ... does not match cached UUIDs`, and the kernel:
  `reason: NECP`. Checked 2026-12-25 on macOS 27.0.1 with a throw-away signed app, about 30 s a run: with different
  UUIDs the installed copy was blocked 9, 12 and 17 times, again and again; with one UUID 1 and 2 times, only at the
  start. Never change the two values, never sign anything as `dev.dogr.backend` without that script, and never give them
  to a program with another identifier (Apple's TN3179 wants a UUID no other program has). Builds up to `0.1.23-d5` have
  UUIDs of their own, so the fault lasts until their folders under `versions/` are gone: close their terminals, and
  the next install removes the folders. The suite can set it off too: its install tests register their scratch app with
  LaunchServices, and an installed copy with another UUID is then blocked or asked about again (seen the same day; the
  question names the installed app, so Allow is the right answer).
- Build output goes where cargo's own `CARGO_TARGET_DIR` says, `target/` when it
  is unset. A machine may point it elsewhere (say, a bigger disk), and
  `AGENTS.local.md` says where this one does: read it before running `cargo` or
  `just`. So never write a literal `target/` into a script: use
  `${CARGO_TARGET_DIR:-target}` as `scripts/install-local.sh` does, or
  `env!("CARGO_BIN_EXE_dogr-backend")` in a test. If the configured folder's disk
  is not mounted, stop and tell the maintainer: do not create the folder
  yourself and do not fall back to `target/`. Unchecked: the Windows `just test`
  recipe still passes `target/debug` to `scripts/fetch-conpty.ps1`.
- `just install` replaces the installed binary and restarts core. Running terminals are kept. It restarts through `scripts/restart-core.sh`, so a core it has to start inherits only the login variables that script lists, not the rest of your shell's. Never run a bare `dgrn server start` or an autostarting `dgrn` command from an agent shell when no core is running: that core, and every terminal it opens, takes your env.
- Real-agent smokes (Claude Code with haiku, Pi with a cheap model) cost
  money. Ask before running them.
- A dependency change (crates or Ghostty) needs `just notices`; a test fails
  if a crate is missing from the notices.
- `rustfmt.toml` width 120 is the format and CI checks it: `just fmt`.
  `just lint` is fmt, clippy, and clippy for Windows from Linux. `just check`
  is lint plus the whole suite. Run it before proposing a commit.

## Taking upstream changes

The rename touches about 170 files, so a plain `git merge upstream/master`
would conflict on every hunk near a renamed string. Instead a local branch
`rebrand` holds only the mechanical output of `scripts/rebrand.py` for
successive upstream commits, and `master` merges that branch. The merge base is
then the previous rebranded upstream tree, so only genuine upstream changes show
up, already renamed. The remote `upstream` is `herdrdev/herdr-core`. Last
upstream commit in master: `74d904e` (update this after every sync). The script
lives only on `master`, so each block starts by copying the current one out;
never reuse an old copy.

Once, when upstream first moves past `2df14d7` (done: the merge base is recorded in master, and the
local branch `rebrand` points at the last rebranded upstream commit; in a clone that lacks it, create it with
`git branch rebrand <second parent of the last "merge upstream" commit>`):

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

`git add -u` is enough: `read-tree` and the script's `git mv` already staged
every add, delete and move, and the script edits only tracked files, so stray
untracked files never reach `rebrand`. After the merge, regenerate the schema
(`DGRN_UPDATE_SCHEMA=1 cargo test -p dogr-backend --test m0`) and the command
docs (`sh scripts/docs.sh --write`), then run `just check`.

- The script renames the crate, skill and schema paths and the names inside
  files (`herdr-core` to `dogr-backend`, `hc` to `dgrn`, `HC_*` to `DGRN_*`).
  It skips `CHANGELOG.md`, `schema/released.openrpc.json` and `vendor/`, and
  keeps upstream's own links, the wire names and `dogr-hc`. Its tests are
  `crates/dogr-backend/tests/rebrand.rs`; a new rule goes in the script and
  there, and shows up in the next sync as ordinary changes to review.
- `python3 scripts/rebrand.py --filter` rewrites a patch (`git format-patch`
  output) from stdin to stdout. Use it to bring a change made for upstream, on a
  branch cut from `upstream/master`, into master.
- If the script stops with `... is left over from an earlier checkout`, the
  folder holds only untracked files that the switch could not remove (on macOS
  usually `.DS_Store`). Delete that folder and run again: going on would rewrite
  the old folder in place.
- Hand decisions (this fork's default release service, identifier-only macOS signature,
  the coexistence test) go into normal commits on `master`, never into
  `rebrand`. A conflict left after the merge means upstream changed a line this
  fork also changed by hand.
- If `Cargo.lock` conflicts, resolve it, then let cargo refresh it.

## Contributing

Work on a branch. The maintainer (brightmar@gmail.com) merges it into `master`
himself once `just check` passes: no pull request, no approval. Anyone else
opens a pull request to `master`; CI must pass and the maintainer approves.
Commit messages: lowercase conventional commits, single line, no AI co-author
lines. Only the maintainer releases (a `v*` tag).
CHANGELOG.md: every release gets a `## [x.y.z] - YYYY-MM-DD` section
(`### New` / `### Fixed`), written at release time from the commits since the
last tag; `just release-prepare` refuses without it. One line per change, in
user words (what a person notices, not code), with the issue or PR number and
`thanks @name` for contributors. Leave out internal changes and fixes for bugs
that never shipped.
