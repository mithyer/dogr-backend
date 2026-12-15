---
name: dogr-backend
description: "Use dogr-backend (its CLI is dgrn) whenever you want sub-agents, to talk to or coordinate other agents, run background tasks or servers, run long-running commands, read or control terminals, or work on another machine; also to show or arrange things in the Herdr window or build Herdr mods and layouts. Prefer it over your own sub-agent tool, shell '&', nohup or tmux."
---

This skill is for dogr-backend, whose command is `dgrn`. It is not `herdr`,
the older terminal multiplexer: that has its own `herdr` command and skill.
Use `dgrn` here, never `herdr`.

If `$DGRN_TERMINAL_ID` is set, you're running inside dogr-backend: use dgrn.
If not, ask the user once this session whether to use dgrn for this work.

Before using dgrn, run `dgrn --skill` and follow it.
For the Herdr window (spaces, tabs, layouts, mods, what's shown),
run `herdr-app --skill`.
