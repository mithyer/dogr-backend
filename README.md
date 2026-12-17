# dogr-backend (`dgrn`)

A fork of [herdr-core](https://github.com/herdrdev/herdr-core) (`hc`), built for the `dogr-desktop` app.

## Compared with herdr-core

Based on herdr-core 0.1.23. The tables list what `dgrn` changes; everything else is herdr-core as it is.

### Shipped

| Direction | herdr-core | dgrn | Advantage |
| --- | --- | --- | --- |
| **Runs beside herdr-core** | `hc`, `HC_*`, `herdr-core` folders, socket and service names | Renamed throughout: `dgrn`, `DGRN_*`, `dogr-backend` folders, socket and service names | Install both on one machine; neither touches the other's terminals, state or service |
| **Scrollback** | Kept in memory only, 5 MiB per terminal; older lines are lost | Every terminal's text also goes to disk in rotating segments, 64 MiB per terminal and 1 GiB in all by default, oldest first (`history_disk_mb = 0` turns it off). Text a `clear` or a reset wiped is left out | `dgrn read web --lines 20000` reaches far past the screen; history stays until the terminal is removed, through core restarts |
| **Crash recovery** | The screen snapshot is written when the core exits or hands over | Checkpoints are written while the terminal runs; after a core crash its history resumes from the last one | No lines lost or repeated after a crash |
| **History API for apps** | A viewer attaches to the raw stream and keeps its own copy of the scrollback | `terminal.history.fetch`, `copy` and `metrics`, plus `history` events: pages around an anchor, styled and run-length encoded with semantic colors, laid out at the viewer's own width (wide CJK and emoji counted exactly) | A viewer holds a window, not the whole scrollback; scrollbars get exact row counts; windows of different widths show one terminal and keep their own themes |
| **Search** | The viewer searches what it holds | `terminal.history.search` reads the live screen and the disk backwards in pages, can be cancelled, and works on other machines too | Find text that is older than any viewer's memory |
| **Light clients** | — | `fetch` takes `max_bytes` (cut a page to a cost) and `plain` (text only, no styles or links) | A slow link or a search-only client asks for less |
| **A macOS folder prompt** | A call that waits on macOS's "allow access to this folder" question can hold up every caller, and nothing says that a question is open | Only the call that needed the answer waits. `server.status` reports the questions on screen and whether Full Disk Access is on ([Security](docs/security.md#telling-a-client-that-a-question-is-waiting)) | Other terminals and calls keep running while the question is open, and an app can point the person at the one switch that ends the questions |
| **Updates** | `hc update` follows herdr-core's releases | `dgrn update` follows this repository's [GitHub releases](https://github.com/mithyer/dogr-backend/releases) (`DGRN_RELEASES_URL` points elsewhere) and orders `-d<build>` versions | An update of one never installs the other |

- The new calls are advertised in `hello.features` (`paged_history`, `disk_search`, `history_fetch_options`), so `dgrn attach` and clients that ignore history work unchanged. History does not store alternate-screen content or Kitty graphics.
- Versions read `<herdr-core version>-d<build>`, such as `0.1.23-d5`: the part before `-d` is the herdr-core release the build is based on, and the build number only goes up, so it alone orders builds.
- Upstream changes are merged through `scripts/rebrand.py` ([AGENTS.md](AGENTS.md) has the steps), fixes made after the last herdr-core release included. For example, an agent waiting at a startup question counts as blocked: `dgrn wait` returns and `dgrn send` refuses.

### Planned

| Direction | herdr-core | dgrn | Advantage |
| --- | --- | --- | --- |
| **Size ownership** | Focusing a pane, clicking in it or dragging its scrollbar takes the terminal's size from the other viewers, which then reflow | Design only, not built. `terminal.claim_size`: a viewer takes the size on typing or an explicit "take control"; focus, click and scroll leave it alone and still send `DEC 1004` focus reports | Looking at a terminal from a second window or a phone no longer reflows it for everyone else |

The design, with the on-disk format and the rollout plan, is in [docs/dogr-backend](docs/dogr-backend/README.md).

### Compatibility

Over SSH a `dgrn` core talks only to `dogr-backend`. The network transport keeps herdr-core's wire constants, so it may still reach herdr-core peers, but that is neither tested nor promised.

## What stays the same

`dgrn` runs programs and coding agents in terminals that stay alive after you leave. Agents can start other agents, send them work and hear back; you can attach to any terminal and take over. Core draws nothing: use it from your shell, an agent or your own app. Agent status comes only from the program, through OSC 7501.

## Install

```sh
curl -fsSL https://github.com/mithyer/dogr-backend/releases/latest/download/install.sh | sh
```

Or build from source with `just install`: it puts `dogr-backend` in `~/.local/bin` with a `dgrn` link beside it and restarts the core. Running terminals keep running either way. `dgrn update` follows this repository's GitHub releases.

How a stopped core gets its environment is in [Configuration](docs/configuration.md#starting-the-core-and-its-environment). Trust and signing are in [Security](docs/security.md).

## Run it and come back

```sh
dgrn run cargo test                  # stream output and wait for it
dgrn run --bg --name web bun dev     # start it and return
dgrn ls                              # see live terminals
dgrn attach web                      # take over; Ctrl+\ detaches
dgrn read web --lines 100            # read without attaching
```

Closing your viewer does not end the program. A waiting run checks in after 180 seconds by default, leaving the program running, and prints the terminal's address so you can read it or wait again. To keep a terminal even if its program is lost, use `dgrn run --keep` ([Kept terminals](docs/configuration.md#kept-terminals)).

## Agents run agents

Give an agent `dgrn --skill`: it prints the agent docs in one read, including how to delegate, wait, report back and clean up. [Templates](docs/templates.md) give an agent a command and a role. After saving the reviewer example from that page:

```sh
dgrn templates
dgrn run --bg --name review reviewer "Review src/x.rs. Read-only."
dgrn send review "Focus on the error path."
dgrn read review --lines 100
```

Agents started inside a dgrn terminal become its children. They report back with `dgrn send` and wait for their children with `dgrn wait --children all`; the parent gets notes when a child needs attention or ends. Children end with their parent unless started with `--outlive-parent` ([When a terminal ends](docs/configuration.md#when-a-terminal-ends)).

## Every machine

```sh
dgrn machine add my-ssh-host --name box
dgrn run --on box --cwd /srv/app cargo test
dgrn attach box/t3
```

Use the address returned by your run, not the example's `box/t3`. Programs and files stay on that machine, and your local core lists its terminals with yours. [Machines](docs/machines.md) covers SSH, custom connections, remote files and reconnecting.

## Status comes from the program

An agent can say it is working, done, blocked or in error through OSC 7501, the Program Status Protocol. Core stores what it reports; it does not guess from screen text or recognize agent brands, and a program that does not report has no status. Use `dgrn get review` for a snapshot or `dgrn events` to follow changes.

## Build your own client

`dgrn schema` prints the request/response API as OpenRPC with JSON Schema, including the `terminal.history.*` calls. [The API docs](schema/README.md) cover connecting, terminal streams, events and status. Use `dgrn connect` to carry the protocol over stdin and stdout, including through SSH.

## Docs

- [Commands](docs/commands.md): generated from the binary's help.
- [Configuration](docs/configuration.md): `config.toml`, the default shell, history limits, draft wait, how terminals end.
- [Machines](docs/machines.md): work across machines.
- [Templates](docs/templates.md): reusable agent roles.
- [Security](docs/security.md): access, state and updates.
- [API](schema/README.md): build a client.
- [dogr-backend design](docs/dogr-backend/README.md): the history storage and API, and the plan for explicit size claims.

For a quick lookup, run `dgrn --help` or a command's help, such as `dgrn run --help`. For agents, use `dgrn --skill`.

## Build from source

You need Rust, Zig 0.17, and just. CI pins the Rust version in [.github/workflows/ci.yml](.github/workflows/ci.yml).

```sh
git submodule update --init --depth 1
cargo build --locked -p dogr-backend
just check
```

`just install` installs this checkout and restarts your core. A running core keeps its environment; if none is running, the one it starts gets only the login's own variables (see `scripts/restart-core.sh`), never the rest of the build shell's. `just docs` refreshes the command reference and `just docs-check` checks it and the examples. See [CONTRIBUTING.md](CONTRIBUTING.md) for contributor setup.

License: [Apache-2.0](LICENSE). `dgrn --licenses` prints the included third-party licenses; after a dependency change, regenerate them with `just notices`.
