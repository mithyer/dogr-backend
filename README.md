# dogr-backend (`dgrn`)

`dgrn` runs programs and coding agents in terminals that stay alive after you leave.
Agents can start other agents, send them work, and hear back; you can attach to any terminal and take over.

Core draws nothing. Use it from your shell, an agent, or your own app.

This is `mithyer/dogr-backend`, a fork of [herdrdev/herdr-core](https://github.com/herdrdev/herdr-core) built for the `dogr-desktop` app.
It is renamed throughout (`dgrn` for `hc`, `DGRN_*` for `HC_*`), so it runs on the same machine as an installed `herdr-core` without touching it.
Upstream changes come in through `scripts/rebrand.py`; [AGENTS.md](AGENTS.md) has the steps.
Versions read `<herdr-core version>-d<build>`, such as `0.1.23-d5`. The part before `-d` is the upstream release the build is based on. The build number only goes up and never restarts from 1 when that part changes.

## Install

Build and install it from source:

```sh
just install
```

That puts `dogr-backend` in `~/.local/bin`, with a `dgrn` link beside it, and restarts the core. Running terminals keep running.
`dogr-backend` shares nothing with an installed `herdr-core` (`hc`): its own `DGRN_*` variables, `dogr-backend` state and config folders, socket and service names let both run on one machine.

Releases are GitHub releases of this repository, `https://github.com/mithyer/dogr-backend/releases`. `dgrn update`
updates from them, and running terminals keep running. Set `DGRN_RELEASES_URL` to another releases page to use that
one instead. The installers are release files too:

```sh
curl -fsSL https://github.com/mithyer/dogr-backend/releases/latest/download/install.sh | sh
```
When a command or app starts a stopped core, Linux and macOS load exports from
your non-interactive login shell, including macOS `.zprofile` settings. Login
PATH takes precedence. Directories available only in the calling shell are
appended. Starts through systemd or launchd also keep settings from the user
service manager, with login exports taking precedence. On Windows, programs
use the user and system environment, including PATH.

Updates and `dgrn server restart` keep the running core's environment.
Use `dgrn server start` for a stopped core or `dgrn server restart --fresh` to
adopt the environment of a shell outside dgrn.
An update that starts the replacement implicitly without a saved environment
uses the platform defaults.

If saving fails, the restart still goes ahead using the start rules above.
Saved settings expire after three minutes and cannot carry over to another boot
on Linux or macOS. On Windows, a restart cut short by a fast reboot can reuse them
once. A plain SIGTERM keeps terminals and screens, but does not save settings.
The new launcher still chooses the session's location and, on macOS, whether it
starts from SSH or launchd.

See [security](docs/security.md) for the trust and signing details.

## Run it and come back

```sh
dgrn run cargo test                  # stream output and wait for it
dgrn run --bg --name web bun dev     # start it and return
dgrn ls                             # see live terminals
dgrn attach web                     # take over; Ctrl+\ detaches
dgrn read web --lines 100            # read without attaching
```

Closing your viewer does not end the program.
A waiting run checks in after 180 seconds by default, leaving the program running.
It prints the terminal's address so you can read it or wait again.

For a terminal you want to keep even if its program is lost, use `dgrn run --keep`.
Recovery starts a fresh shell, never reruns the task.
A normal exit or an explicit kill still ends it.

To show a lost kept program's last saved screen above the new shell, set
`restore_screen = true` in the same config.toml described below. It defaults
to false. Changes apply at the next recovery. A divider marks where the old
program ended; on Windows its screen is in history. `dgrn read` includes that
old output, so scripts reading it can match text from the lost program. Each saved screen
is consumed or discarded once, even with the setting off. A power cut that
saves nothing starts blank.

## Default shell

With no program, `dgrn run --bg` starts the machine's shell: `$SHELL` (or
`/bin/sh`) on Unix, PowerShell 7 on Windows if available, else Windows PowerShell.
Override it in `~/.config/dogr-backend/config.toml` (Windows:
`%APPDATA%\dogr-backend\config.toml`, or `$XDG_CONFIG_HOME/dogr-backend/config.toml`
when set):

```toml
shell = ["nu"]
# Windows Git Bash (literal strings keep backslashes):
# shell = ['C:\Program Files\Git\bin\bash.exe', '--login', '-i']
```

The list is an executable followed by separate arguments, without extra path
quoting. It must contain a nonempty executable. Changes apply to the next new
shell or `keep` recovery, including recovery after a restart; no restart is
needed. Running terminals, explicit programs, and quoted command lines keep
their behavior. A bad setting reports a config error; a shell that cannot start
reports `spawn_failed`. Recovery stays pending and retries, with errors in
`core.log` (config) or `holder.log` (spawn); it never silently falls back to another shell.

## Draft wait

Sends and parent notes wait for you to send or clear an unfinished draft,
up to 60 seconds after your last key. In the same config.toml:

```toml
notes_quiet = 3 # seconds of quiet before a parent note
draft_wait = 60 # seconds a draft holds sends and notes; 0 keeps only the quiet pause
```

Both settings apply to the next delivery without restarting the core. Values must
be finite seconds that fit in a duration (a negative value means 0). If the config is invalid,
delivery uses defaults and logs the config error once in `core.log`.
Reverse sends allow at least the default 60-second draft hold.
A parent configured above 60 seconds can still outwait a child configured below
that parent's limit and cause its reverse send to time out.

## Agents run agents

Give an agent `dgrn --skill`. It prints the agent docs in one read, including how to delegate, wait, report back, and clean up.

[Templates](docs/templates.md) give an agent a command and a role.
After saving the reviewer example from that page:

```sh
dgrn templates
dgrn run --bg --name review reviewer "Review src/x.rs. Read-only."
dgrn send review "Focus on the error path."
dgrn read review --lines 100
```

Agents started inside a dgrn terminal become its children.
They can report back with `dgrn send` and wait for their children with `dgrn wait --children all`.
The parent gets notes when a child needs attention or ends.
Children end with their parent unless started with `--outlive-parent`.
On Unix, ending a terminal hangs up its program and foreground job, rather than
hunting down detached programs. Programs deliberately detached with `nohup` or
`setsid` can keep running, including background servers (their ports stay busy).
An unexpected holder loss still uses inherited cleanup tokens to end abandoned
programs, including detached ones. Windows keeps its job-object cleanup.
Terminals kept alive through an update retain their old holder's behavior until
recreated.

## Every machine

```sh
dgrn machine add my-ssh-host --name box
dgrn run --on box --cwd /srv/app cargo test
dgrn attach box/t3
```

Use the address returned by your run, not the example's `box/t3`.
Programs and files stay on that machine. Your local core brings its terminals into the same list.
[Machines](docs/machines.md) covers SSH, custom connections, remote files, and reconnecting.

## Status comes from the program

An agent can say it is working, done, blocked, or in error through OSC 7501, the Program Status Protocol.
Core stores what it reports. It does not guess from screen text or recognize agent brands.
A program that does not report status has none.

Use `dgrn get review` for a snapshot or `dgrn events` to follow changes.

## Build your own client

`dgrn schema` prints the request/response API as OpenRPC with JSON Schema.
[The API docs](schema/README.md) cover connecting, terminal streams, events, and status.
Use `dgrn connect` to carry the protocol over stdin and stdout, including through SSH.

## Docs

- [Commands](docs/commands.md): generated from the binary's help.
- [Machines](docs/machines.md): work across machines.
- [Templates](docs/templates.md): reusable agent roles.
- [Security](docs/security.md): access, state, and updates.
- [API](schema/README.md): build a client.
- [dogr-backend design](docs/dogr-backend/README.md): a proposal, not built yet. Disk-backed history, paged reads and search for `dogr-desktop`, with the migration plan.

For a quick lookup, run `dgrn --help` or a command's help, such as `dgrn run --help`.
For agents, use `dgrn --skill`.

## Build from source

You need Rust, Zig 0.16, and just. CI pins the Rust version in [.github/workflows/ci.yml](.github/workflows/ci.yml).

```sh
git submodule update --init --depth 1
cargo build --locked -p dogr-backend
just check
```

`just install` installs this checkout and restarts your core. Running terminals keep running. A running core keeps its environment; if none is running, the one it starts gets only the login's own variables (PATH, HOME, USER, SHELL, locale, SSH agent and markers, display, session paths; see `scripts/restart-core.sh`), never the rest of the build shell's.

`just docs` refreshes the command reference. `just docs-check` checks it and the examples; CI runs the same tests.

See [CONTRIBUTING.md](CONTRIBUTING.md) for contributor setup and checks.

License: [Apache-2.0](LICENSE). `dgrn --licenses` prints the included third-party licenses.
After a dependency change, regenerate them with `just notices`.
