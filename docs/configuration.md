# Configuration and behavior

Settings live in `config.toml`: `~/.config/dogr-backend/config.toml` (Windows:
`%APPDATA%\dogr-backend\config.toml`, or `$XDG_CONFIG_HOME/dogr-backend/config.toml`
when set). The sections below say when a change applies.

## Starting the core and its environment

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

## Default shell

With no program, `dgrn run --bg` starts the machine's shell: `$SHELL` (or
`/bin/sh`) on Unix, PowerShell 7 on Windows if available, else Windows PowerShell.
Override it in `config.toml`:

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

## Kept terminals

For a terminal you want to keep even if its program is lost, use `dgrn run --keep`.
Recovery starts a fresh shell, never reruns the task.
A normal exit or an explicit kill still ends it.

To show a lost kept program's last saved screen above the new shell, set
`restore_screen = true` in `config.toml`. It defaults
to false. Changes apply at the next recovery. A divider marks where the old
program ended; on Windows its screen is in history. `dgrn read` includes that
old output, so scripts reading it can match text from the lost program. Each saved screen
is consumed or discarded once, even with the setting off. A power cut that
saves nothing starts blank.

## History

Every terminal keeps the text it printed on disk, so `dgrn read web --lines 20000`
can go back past the screen's memory, and so can apps through the
`terminal.history.*` calls ([API](../schema/README.md)). Three settings:

```toml
history_mb = 5               # scrollback kept in memory per live terminal (MiB)
history_disk_mb = 64         # disk one terminal's history may take (MiB); 0 stores none
history_disk_total_mb = 1024 # disk all terminals' histories may take together (MiB)
```

Past a limit the oldest text goes first, finished terminals before running ones, and each
terminal keeps its newest piece. `history_disk_mb = 0` applies to terminals started or
adopted afterwards. [Security](security.md) says where the files live and when they are deleted.

## Draft wait

Sends and parent notes wait for you to send or clear an unfinished draft,
up to 60 seconds after your last key. In `config.toml`:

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

## When a terminal ends

Agents started inside a dgrn terminal become its children, and children end with
their parent unless started with `--outlive-parent`.
On Unix, ending a terminal hangs up its program and foreground job, rather than
hunting down detached programs. Programs deliberately detached with `nohup` or
`setsid` can keep running, including background servers (their ports stay busy).
An unexpected holder loss still uses inherited cleanup tokens to end abandoned
programs, including detached ones. Windows keeps its job-object cleanup.
Terminals kept alive through an update retain their old holder's behavior until
recreated.
