# Security and trust

Core runs commands with your account's access. It is not a sandbox or a permission broker for agents.
Anyone who can connect to its API can run commands, read and change files, and control its terminals with that access.

[Back to the README](../README.md) · [API](../schema/README.md) · [Report a vulnerability](../SECURITY.md)

## What runs

The CLI starts a background core when it needs one.
Holder processes own the terminals so a core restart or update can leave programs running.
Programs run as the account that runs core, with its filesystem and network access.
Templates are shell commands and opening instructions, not isolation rules.

Do not run core as root or as an administrator unless you intend to give its clients that access.
A status of blocked can prevent a normal send, but it is not an access boundary against another client.

## Who can connect

On Unix, core listens on a local Unix socket, not a public TCP port.
It creates its state and socket directories with mode 0700.
It does not repair permissions on directories that already exist.
Keep custom socket paths in directories only your account can enter.
There is no separate API password or per-client permission check.
Other programs running as your account are part of the trust boundary.

On Windows, core uses named pipes. Their access rules allow the current account and SYSTEM.
The integrity label prevents a lower-integrity process from controlling an elevated core.
State files use the filesystem's directory permissions; core does not install a separate Windows state-directory ACL.

Do not expose the socket or forward the raw API to people you would not trust with a shell on that machine.

## Sessions

The default session is named default.
Setting `DGRN_SESSION` selects a separate core, terminals, and state directory:

```sh
DGRN_SESSION=scratch dgrn ls
```

Sessions are useful for tests and separate sets of work.
They are not security boundaries: another process under the same account can select the same session.
Config and templates are shared across sessions in the same config home.
Tests should also use scratch XDG directories so they do not touch your real state or config.

## Remote trust

SSH handles login, host keys, and encryption. Core carries its protocol through that connection.
A custom connection command must provide its own trust and transport guarantees.
Core does not add another encryption layer or authenticate a remote user itself.

Adding a machine gives local clients access to its dgrn account's commands, files, and terminals.
Trust the destination, the SSH target, and any custom connection command.
Machine installation or update copies executable code there and restarts that session's core.
Forgetting a machine removes the connection here, not its remote programs or state.
See [machines](machines.md).

## State and endpoints

| Item | Default |
| --- | --- |
| Unix state | `~/.local/state/dogr-backend/<session>/` |
| Unix config | `~/.config/dogr-backend/config.toml` |
| Windows state | `%LOCALAPPDATA%\dogr-backend\<session>\` |
| Windows config | `%APPDATA%\dogr-backend\config.toml` |
| Templates | A templates directory beside the config file |

`XDG_STATE_HOME` and `XDG_CONFIG_HOME` override the state and config homes on both platforms.
On Unix, sockets live under `$XDG_RUNTIME_DIR/dogr-backend/` when set.
Otherwise core uses `/run/user/<uid>/dogr-backend/` if that runtime directory exists, then falls back to the session's state directory.
The client socket is named `<session>.sock`; holder sockets sit beside it.
On Windows, pipe names include the account name and session.

`DGRN_SOCKET` overrides the client endpoint. Otherwise the socket setting in config can override it.
A custom endpoint does not move the state directory.
Keep Unix socket paths short; the OS limits their length.

State includes terminal records, saved screens and history, machine connections, peer records, and API documents.
Every terminal also keeps the text it printed in `history/<terminal>/`, so `dgrn read --lines` can go back further than the screen's memory (`history_mb`). It is written as it scrolls by, whatever the program printed. Each terminal keeps at most `history_disk_mb` of it (64 by default) and all terminals together at most `history_disk_total_mb` (1024); past a limit the oldest text goes first, finished terminals before live ones, and the newest piece of each terminal always stays. `history_disk_mb = 0` keeps no history at all. It goes when the terminal is removed (`dgrn rm`, or when a finished terminal expires after 24 hours); killing a terminal does not delete it.
Core and holder logs also live there. Treat the whole directory as private: terminal output and saved screens may contain secrets.
State is not encrypted by core. Removing state is destructive, not a way to stop running programs safely.

### What a client learns of a resume command

A program can report the command that starts it again (OSC 7577); core keeps it for a terminal that is lost.
The command may carry private arguments, so no terminal record, event or listing contains it.
`terminal.resume_args` gives a client the program's name, its folder, and the values of the arguments the client names, such as `--session`; never the token or the rest of the command.
The answer is `null` while there is no such command: the program never reported one, took it back, or ended.
This keeps secrets out of ordinary answers. It is not an access boundary: a client can control the terminal anyway.

## macOS asks about folders

The first time a program in a terminal reads Desktop, Documents, Downloads, a network volume or a removable volume, macOS asks whether "Dogr Backend" may. Core and its holders, which keep the terminals, answer to macOS for those programs, so the question names Dogr Backend, not the program.
These are five separate questions, each asked once: an answer covers every folder of that kind. Choosing "Don't Allow" makes the program's file calls fail with "Operation not permitted"; change it in System Settings, Privacy & Security, Files and Folders.

Full Disk Access is a single switch that covers all five and ends the questions:

1. Open System Settings, Privacy & Security, Full Disk Access.
2. Press `+` and choose `~/.local/share/dogr-backend/Dogr Backend.app` (a link to the installed app; `dgrn` and `dogr-backend` in `~/.local/bin` are links into it too).
3. Turn the switch on.

macOS offers no way for a program to ask for Full Disk Access with a dialog of its own, so this step is always done by hand. Release builds are signed with a fixed identity, so the answers survive updates. A development build signed ad-hoc is a new program to macOS after every rebuild and is asked again; `AGENTS.md` says how to sign development builds with one local certificate.

### Telling a client that a question is waiting

A question is easy to miss: it appears over whatever else is open and waits until somebody answers. A core that runs from the Dogr Backend app therefore reports the questions on screen, in the `folder_access` field of `server.status`:

```json
"folder_access": {
  "full_disk_access": false,
  "asking": [{"folder": "documents", "since_ms": 1797494670924}],
  "app": "/Users/me/.local/share/dogr-backend/Dogr Backend.app"
}
```

- `asking` lists one entry per folder (`desktop`, `documents`, `downloads`, `network_volumes`, `removable_volumes`), oldest first, until the person answers. `since_ms` is the Unix time the question appeared, so a client can tell a new question from one it has already shown.
- `full_disk_access` is `true` when core can open a file that only Full Disk Access allows, `false` when macOS refuses and `null` when that cannot be told (before the first check, for example). With it `true`, `asking` is always empty.
- `app` is the path to add under Full Disk Access.
- The field is absent off macOS and when the core does not run from the app (a plain binary, a test), because macOS keeps its answers per app and there is nothing to say then.
- A core that reports it also lists `folder_access` in `hello.features`, so a client reads that once instead of asking every core for its status. A core without the feature has no such field, and a client must not treat "no field" as "no question" on a core that does not announce it.

`dgrn server status` prints the same thing in words while a question is waiting.

How it knows: core reads macOS's own record of the questions (`log stream` on the privacy service `tccd`, which needs no privilege) and checks every few seconds whether it can open a file that only Full Disk Access allows, which asks nothing. It never answers a question and cannot show one. The record's format is not an Apple interface: if it changes, or `log` is unavailable, no questions are reported and everything else works as before.

Only questions macOS asks for Dogr Backend itself (the identifier `dev.dogr.backend`) are reported. A question is asked for the holder that keeps the terminal, not for the program that touched the folder, which is why every program of a terminal shares the answer.

## Updates and signing

```sh
dgrn update
dgrn update --version 0.1.5
```

The version form means at least that version, not an exact downgrade.
Updates restart the core while holders keep the terminals running.
An update may also restart an older running core when the installed binary is already current.

Release installers and updates download a manifest and check the archive's SHA-256 against it.
The default release service is this repository's GitHub releases page; `DGRN_RELEASES_URL` replaces it (use an HTTPS one you trust).
It is never the upstream herdr-core service, which would replace this program.
This trusts the release service and HTTPS; a checksum is not an independently signed release manifest.
The manifest is not verified with a separate signing key.

Windows release builds are not signed: the release workflow has no Windows signing step. Windows may block them
(SmartScreen), and only the checksum in the manifest ties a download to the release.
macOS builds are signed and notarized by the workflow when the repository has the Apple secrets.
Do not assume every downloaded build is signed.

`dgrn update --from /path/to/dogr-backend` installs a local build instead of downloading one.
Only use a build you trust. The updater's compatibility checks are not a review of its code.

On macOS, a release that ships `Dogr Backend.app` installs as that bundle when dgrn is installed under your home folder and not as root.
The installer and `dgrn update` refuse the bundle unless `codesign` finds the identifier `dev.dogr.backend`. The signing team is not checked: this fork has no Developer ID team of its own, so an ad-hoc signature is enough.
Once dgrn runs from the bundle, an update will not replace it with a bare executable.
As root or outside your home folder, they install the plain `dogr-backend` executable, checked only by its SHA-256.
The release service, or the file given to `dgrn update --from`, is therefore trusted as it is.
