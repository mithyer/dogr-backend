# dogr-backend

If AGENTS.local.md exists, read it too: the maintainer's local rules.

`dogr-backend` (alias `dgrn`) is a terminal runtime for coding agents: it runs
programs in terminals, keeps them alive, relays raw bytes to any viewer,
reads status from OSC 7501, and lets agents start, talk to, read, wait on and
get notified by other agents. It draws nothing.

Read the code. This file only holds what reading won't tell you: the rules,
the traps, and the handful of decisions that look arbitrary until you know
why.

Can (`ogulcancelik`) maintains it. The code is authoritative; ask the
maintainer about conflicting requirements.

This is the `mithyer/dogr-backend` fork of
[herdrdev/herdr-core](https://github.com/herdrdev/herdr-core) (binary `herdr-core`,
command `hc`). It runs beside an installed herdr-core, so it shares nothing
with it: environment variables are `DGRN_*`, folders, sockets, service and
launchd names are `dogr-backend` / `dgrn`. Never add an `HC_*` variable or a
`herdr-core` / `hc` path or label. The wire protocol with Herdr peers and its
cloud (ALPN, invite and header names, `*.herdr.dev` hosts) keeps its old names
on purpose. `dgrn update` has no default release service (`DGRN_RELEASES_URL`);
the upstream one would install herdr-core over this program.
To take upstream changes, do not `git merge upstream/master`: follow the
"Upstream sync" recipe in `docs/dogr-backend/rollout.md`. `scripts/rebrand.py`
only renames; every other decision is a normal commit on master.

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
- libghostty-vt comes from fresh upstream Ghostty master, not Herdr's
  vendored copy.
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
- `just install` replaces the installed binary and restarts core. Running terminals are kept. It restarts through `scripts/restart-core.sh`, so a core it has to start inherits only the login variables that script lists, not the rest of your shell's. Never run a bare `dgrn server start` or an autostarting `dgrn` command from an agent shell when no core is running: that core, and every terminal it opens, takes your env.
- Real-agent smokes (Claude Code with haiku, Pi with a cheap model) cost
  money. Ask before running them.
- A dependency change (crates or Ghostty) needs `just notices`; a test fails
  if a crate is missing from the notices.
- `rustfmt.toml` width 120 is the format and CI checks it: `just fmt`.
  `just lint` is fmt, clippy, and clippy for Windows from Linux. `just check`
  is lint plus the whole suite. Run it before proposing a commit.

## Contributing

Work on a branch and open a pull request to `master`. CI must pass and Can
approves; merges are squashed. Commit messages: lowercase conventional
commits, single line, no AI co-author lines. Only Can releases (a `v*` tag).
CHANGELOG.md: every release gets a `## [x.y.z] - YYYY-MM-DD` section
(`### New` / `### Fixed`), written at release time from the commits since the
last tag; `just release-prepare` refuses without it. One line per change, in
user words (what a person notices, not code), with the issue or PR number and
`thanks @name` for contributors. Leave out internal changes and fixes for bugs
that never shipped.
