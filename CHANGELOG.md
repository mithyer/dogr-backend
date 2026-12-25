# herdr-core changelog

## [0.1.23-d6] - 2026-12-25

### Fixed
- **On macOS, programs in terminals no longer lose the local network now and then after an update of the core.** While terminals from before an update were still open, macOS could take the new core for the old one, and connections to devices on the local network failed with `No route to host`, mostly after Wi-Fi dropped and came back. Every build now carries the same program identity (the executable UUID), so macOS cannot mix them up. Copies of 0.1.23-d5 and older can still cause it until their terminals are closed and the next update removes them; macOS may ask for the Local Network permission once more after this update.

## [0.1.23-d5] - 2026-12-22

### New
- **An app can ask which session the agent in a terminal is in.** `terminal.resume_args` gives the program, its folder and the values of the arguments the app names (such as `--session`) from the command an agent reported for its next start (OSC 7577). The token and the rest of the command are never sent. It also works for a terminal on another machine whose core has this version.

## [0.1.23-d4] - 2026-12-19

### Fixed
- **A viewer that reaches this core through another core no longer loses output when it falls far behind.** When a long full redraw (several megabytes) piled up past 4 MiB for a relayed viewer, the output was dropped without a word and the screen could stay half drawn. The core now closes that stream, attaches again, and sends a fresh paint of the screen; the history the viewer already has is kept.
- **A macOS update of the core stops asking for the Local Network permission again.** The still-running old core now moves into a fixed folder slot instead of a new one each time, so macOS recognises it as the program it already allowed.

## [0.1.23-d3] - 2026-12-18

### New
- **A search of a terminal's history can read a regular expression.** `terminal.history.search` takes `regex` (Rust `regex` syntax, matched against each line without regard to case; write `(?-i)` to make it exact); a pattern that does not compile is refused as `invalid_params`. A core that can do it lists `regex_search` in `hello.features`, and an older core ignores the field and searches for the text itself, so a client checks the feature first.
- **A core that runs from the Dogr Backend app reports the folder questions macOS asks.** `server.status` has a `folder_access` field while a question waits on the screen, and the core lists `folder_access` in `hello.features`, so a client reads that once instead of asking every core for its status (`docs/security.md`).

## [0.1.23-d2] - 2026-12-17

The first published release of `dogr-backend`. `0.1.23-d1` below was prepared but never published, so everything under it is part of this release too.

### New
- **A history page can be cut to a cost and sent as plain text.** `terminal.history.fetch` takes `max_bytes` (the most the page may cost a viewer that keeps it, at least 1) and `plain` (only the text: no styles and no links), so an app on a slow link or one that only searches can ask for less.

### Changed
- **The width a viewer gives to the history calls may be 1 column.** `terminal.history.fetch`, `metrics` and `search` accepted at least 2 before; now at least 1.
- **An `around` page fills greedily.** The docs now say so, and `max_bytes` has a schema minimum of 1.

### Fixed
- **History cases found in an audit.** The text a terminal kept is now right after a core restart, in a full-screen program (alternate screen), at the storage limits, after a resize reflows the rows, and in what the history calls answer.
- **A macOS folder question stops only its own caller.** When macOS asks the person to allow a folder for the core, only the call that needed it waits; the other calls and terminals of the core keep running.
- **The development build links and signs the core again** with the newer cargo layout (`scripts/dev-link`); releases are not affected.

### Build
- Rust 1.100.1 and Zig 0.17.1 (the newest stable of each) are used by CI and by the release workflow.

## [0.1.23-d1] - 2026-12-15

The first release of `dogr-backend`, a fork of herdr-core 0.1.23 built for the dogr-desktop app. Everything below is new compared with herdr-core.

### New
- **It runs beside herdr-core.** The program is `dogr-backend` with the command `dgrn`; its variables (`DGRN_*`), folders, socket and service names are its own, so an installed herdr-core (`hc`) is never touched.
- **Every terminal keeps the text it printed on disk.** `dgrn read --lines N` now reaches back past the screen's memory, up to `history_disk_mb` per terminal (64 by default) and `history_disk_total_mb` in all (1024); past a limit the oldest text goes first, finished terminals before live ones. `history_disk_mb = 0` turns it off.
- **After a core crash the history of a terminal is picked up from a saved checkpoint**, so its lines are neither lost nor repeated.
- **`dgrn read` leaves out what a terminal erased.** Text wiped by `clear` or a reset, or left behind when a kept terminal starts a new shell without `restore_screen`, no longer comes back.
- **Apps can page through, search and measure a terminal's history.** The new calls `terminal.history.fetch`, `copy`, `metrics` and `search`, and `history` events for subscribers that ask for them, serve viewers such as dogr-desktop. They are not CLI commands.
- **`dgrn update` reads this repository's GitHub releases** and orders `-d<build>` versions such as `0.1.23-d5`.

### Fixed
- **An agent waiting at a startup question now counts as blocked.** Before, an agent that reported a blocked question (like a trust dialog) before any status of its own showed no status: `dgrn wait` kept waiting and `dgrn send` or a template typed into the dialog. Now `dgrn wait` returns, `dgrn ls` shows `blocked`, and `dgrn send` refuses. (From herdr-core, after 0.1.23.)

## [0.1.23] - 2026-12-01

### New
- **Kept terminals bring their program back.** A program that tells the terminal how to resume it (OSC 7577; pi does) starts again in its folder after a reboot, a crash or a core stop, instead of leaving a bare shell. (#429, #433)
- `hc ls` can print a table: `hc ls --format table`. (#363, thanks @archit15singh)

### Fixed
- **Terminals no longer inherit the environment of whatever started the core.** Before, a core started from a Claude Code session or another tool passed that program's variables (like `CLAUDE_CODE_*`) to every terminal. Now a stopped core always starts from your login environment. On Windows, terminals get the user and system environment. (#86, herdr-app#1329)
- **When terminals end unexpectedly, the core now says so in core.log**, with which holder went away and how many terminals it took. Before, nothing was logged.
- Closing a terminal no longer leaves a full-screen program frozen in the background. (#387, thanks @L1meSn0w)
- If the core crashes right after a restart, the terminal's screen from before the restart is no longer lost. (#329, thanks @lmlinux)
- Watching a terminal that prints a lot of colored text no longer drops output. (#403, thanks @devsunb)
- `hc send` no longer waits 60 seconds after a program's reply to the terminal was mistaken for typing. (#374, thanks @jchen0824)
- A terminal shown in several windows answers an image query once, not once per window.
- When a machine's line drops, the reconnect notice no longer pushes the screen into scrollback. (#356, thanks @archit15singh)
- Subscriptions report the same status time as `hc get` for terminals on other machines. (#350, thanks @archit15singh)
- Terminals report the bundled Ghostty version in `TERM_PROGRAM_VERSION`.

## [0.1.22] - 2026-11-22

### New
- **A subscription can name the documents it wants, instead of receiving every one.** `hc events --doc <name>` (repeatable; a name ending in `*` is a prefix) delivers only those document changes, so a program that watches a single document no longer gets every document change on the machines it watches, and no longer has to filter them out itself. An unfiltered subscriber still hears every document, and existing terminal filters keep their behavior; a subscriber that selects a terminal and also names documents hears both. (#273, thanks @felixzsh)

### Fixed
- **A full disk no longer leaves the core unable to start terminals.** Before, new terminals could fail with "registry writer stopped" until the core restarted. Now saving resumes once there is space again, and send, wait and keys keep working meanwhile. While a save fails, `hc run` reports an error even if the program already started: check `hc ls --all` before running it again. Stopping and restarting the core also work on a full disk. (#249, #270, thanks @sundarshahi)
- **Pasting a big file or screenshot into a terminal on another machine no longer freezes it.** Between updated cores files now travel in pieces, so the terminal and the machine link stay responsive while it sends. Machines on older cores, and pastes relayed through another machine, still send the file in one go.
- A second core with another state folder no longer takes over a core that is already running on the same socket and ends its programs. (#200, thanks @deepcoldy)
- After a reconnect, a remote terminal keeps the size of the window you last used, even when you resize or switch windows while it reconnects. (#271, thanks @tiago-peixoto)
- On Windows, `hc connect` waits for the replies to its requests before it exits when its input ends. (#274, thanks @sundarshahi)
- A program started on another machine can reach the terminal that started it while its first foreground run is still going. (#264, thanks @JinJieBeWater)
- The manual says that `hc exec` ends commands after 60 seconds by default. (#262)

## [0.1.21] - 2026-11-12

### New
- **Remote Linux machines warn when their programs would stop at logout.** Where the machine's login settings end your programs once your last SSH login closes, `hc machine add`, `hc server status` and Herdr's machine list say so, with the one command that fixes it.
- After a reboot, a kept terminal can show its program's last screen above the new shell, so you can see where you were. Turn it on with `restore_screen = true` in config.toml; it's off by default. (#260, thanks @sundarshahi)

### Fixed
- **On Windows, Herdr sees the program running in a PowerShell or cmd terminal,** so agents started from a shell show their name and status, and Ctrl+C on a plain program reports that it stopped. (#70, #72, thanks @yetone)
- **On Windows, terminals start when PowerShell 7 is installed but its folder isn't on PATH.** Before, every new terminal failed. (herdr-app#967)
- **A machine whose SSH login fails, like a passphrase key that isn't in an agent, no longer retries every few seconds.** It shows that it needs a login and retries after 2, 5, then every 10 minutes, so servers with fail2ban or CrowdSec don't ban you. A locked ssh-agent that unlocks later still reconnects by itself, and `hc machine login` reconnects at once.
- Remote Linux cores started over SSH get your login profile's environment, so tools in `~/.local/bin` and the like are found in terminals there. (herdr-app#873)
- Programs that ask whether the terminal can show images get the answer from the Herdr window showing them. (#241, thanks @factory-ain3sh)
- After restarting Herdr while vim or less is open, the pane shows the right screen when the program exits.
- `hc wait` on an agent that crashes or exits says `exit` with its code, as documented. (#221, thanks @connorburgess)
- Calling `hc wait` many times no longer grows the core's memory. (#230, thanks @CMU02)
- Watching a terminal with `hc attach --observe` no longer resizes it. (#199, thanks @deepcoldy)
- After a core crash, apps see each agent's current status. (#183, thanks @abhijit-s)
- The install script works on servers whose temp folder can't run programs, for installs and updates. (#116, thanks @y2hhbw)
- The "line lost; reconnecting" notice shows even when the line drops in the middle of an image. (#236, thanks @aldanor)
- `terminal.list` always includes `machines`, as the schema says. (#235, thanks @CMU02)

## [0.1.20] - 2026-11-10

### New
- `hc server restart --fresh` takes your current shell's environment for new terminals without ending running programs. Run it from a terminal outside Herdr if an agent started Herdr with unwanted settings.
- On Windows, `hc machine add --via` works: it takes a program and its arguments, so WSL can be a machine with `hc machine add --via 'wsl.exe -d Ubuntu -e sh -c' --name wsl`. (#128)

### Fixed
- **On macOS, quitting an app you started from a terminal no longer leaves a "running in background" entry that ends every terminal when you stop it.** Terminals opened before this update keep the old behavior until you close them: stopping such an entry can still end those older terminals, and on macOS 27 an app that left an entry before the update can leave one more. (#140)
- **On macOS, terminals opened after you log out and back in work again:** they find your user, ssh works, and they use the new login's ssh agent. Terminals from before the logout keep running. (#210)
- **On macOS, the core starts separately from the Herdr app, also right after login or a reboot.** Before, it often ended up running inside the app then, so force quitting Herdr ended those terminals.
- Every terminal gets a real terminal type (`TERM=xterm-256color`), also when the command that started it ran in a shell with `TERM=dumb`, like an agent's, so tmux, vim and htop start. (#205)
- `hc machine add` accepts a host whose name looks like a terminal id (`t440s` becomes the machine `t440s-2`), and `hc machine add user@host:2222` typed in a terminal works. (#206)
- On Linux and macOS, when an agent exits back to your shell (bash, zsh, fish), its terminal stops showing the agent's last status. (#166, thanks @jorgeacortes)
- `hc wait --output` finds text that arrived split in the middle of a character. (#129, thanks @chanyang721)
- `hc keep --off` on a terminal that is already gone reports it as finished. (#125, thanks @chanyang721)
- The core no longer spins when a kept terminal with helpers has lost its program. (#124, thanks @chanyang721)
- A message sent from a plain shell on another machine arrives without an agent tag. (#119, thanks @CMU02)
- A command run right while the core restarts no longer fails with "core did not start".
- Agent messages and parent notes wait for you to send or clear an unfinished draft, instead of submitting it with their message. A draft left alone holds messages for at most a minute by default; `draft_wait` in config.toml sets the limit in seconds, and `0` keeps only the quiet pause. Sends to another machine wait too, once both machines are updated. (#64, thanks @pruett)

## [0.1.19] - 2026-11-07

### New
- **On Linux and macOS, programs you deliberately detach keep running when their terminal closes, like in tmux.** A dev server or job started with `nohup`, `setsid` or as a daemon survives closing its pane, so its port may stay busy until you stop it. Windows still ends everything a terminal started. Terminals opened before this update keep the old behavior until they're reopened. (#136)
- **Updates and `hc server restart` keep the environment the core started with.** Running an update from a shell with, say, `NO_COLOR=1` no longer turns colors off in every new terminal. Stopping and starting the core takes a fresh environment. The update to 0.1.19 itself still takes the updater's environment once. (#20, #21, thanks @JJLiebig)

### Fixed
- On older Linux like RHEL or Rocky 8 (systemd 239), the core starts and restarts as a service. (#135, thanks @FredKhayat)
- On Windows, programs installed under a system PATH entry like `%ProgramFiles%\...` (PowerShell 7, Git, starship) are found in terminals, as in Windows Terminal. (herdr-app#631)
- `hc attach` no longer garbles a character that was half printed when you attached. (#144, thanks @sundarshahi)
- A core that's slow to start, right after an update for example, gets 15 seconds before hc reports that it didn't start.

## [0.1.18] - 2026-11-04

### New
- **On macOS, the core is now its own app, Herdr Core.** macOS asks once to let Herdr Core reach your local network (the prompt may say herdr-core) and once for the microphone. After that, programs in your terminals can reach machines on your network (like a model server) and use the mic. Terminals opened before the update need to be reopened once to get this. (#100)
- On macOS, after a later core update, macOS may ask once more about the local network, or terminals opened before that update may need reopening.
- On macOS, if you update with `hc update` in a terminal, run it again when hc asks you to. Herdr's own updates do this for you.
- `hc wait --children` waits for a helper that was given a task when it started until that task is done. (#94)
- Apps can start a terminal at the size and colors of the pane it will show in. (#88, thanks @tajchert)

### Fixed
- A template's first message is retried for up to a minute, and a message that still can't be sent shows in `hc get`. (#85)
- Answers a terminal sends back on its own no longer make an idle viewer take over the terminal's size. (#69)
- On macOS, the core can have many more files open at once (it was limited to 256). (#110)
- `hc ls` and `hc get` show the folder a terminal is in now, not just where it started.
- Templates saved with Windows line endings work.
- Programs no longer get a display whose X or Wayland server is gone. (#78, thanks @baozich)

## [0.1.17] - 2026-11-02

### Fixed
- On macOS, quitting Herdr no longer stops your agents, even when Herdr isn't allowed to run in the background. The core now runs apart from the app. Agents that were already running before the update pick this up the next time they start. (herdr-app#294)
- The core no longer freezes every terminal while it saves to disk.
- On Linux machines without polkit, terminals start right away instead of after 25 seconds. (#62)
- Reading a full-screen agent that waits at a prompt answers at once instead of after 25 seconds, and never scrolls the prompt. (#60)
- A template started on another machine that takes longer than 30 seconds to get ready no longer fails, and its agent can still report back. (#63)
- `hc send` with arguments that aren't valid text says so instead of crashing. (#50)
- Emoji like ✍️ and ❤️ take two cells, as in Ghostty. (#58, thanks @occultsound)

### New
- Add machine takes a port: `hc machine add can@server:2222`. (#66, thanks @sundarshahi)
- Watching a terminal without controlling it (`observe`) can ask to be told when its size changes. (#53)
- The macOS core is signed with Herdr's Developer ID, so permissions you give it stay across updates.
- `hc --skill` shows agents how to run slow commands without blocking themselves.

## [0.1.16] - 2026-10-31

### Fixed
- Terminals no longer freeze when the core falls behind or loses touch with its holder: it reconnects and keeps your programs running. (#47)
- Images in yazi and other programs no longer spill as text over a slow connection.
- Programs pick up the new colors when you change the theme or switch between light and dark. (#46, thanks @geoqiao)
- Adding a Windows machine works in any Windows language, and when its SSH shell is PowerShell. (#49, #23)

### New
- Choose the shell new terminals start with, with `shell = [...]` in config.toml. (#24, thanks @JJLiebig)

## [0.1.15] - 2026-10-30

### New
- Release archives include third-party license notices, also available with `hc --licenses`.

### Fixed
- Kept terminals and their spaces come back after a reboot or shutdown.
- On macOS, new terminals start as login shells, so Homebrew and the rest of your `.zprofile` load.
- The core starts on RHEL, AlmaLinux and Rocky Linux 8. (herdrdev/herdr-app#126)
- A core installed by a package manager, or in a folder you can't write, is no longer offered updates it can't apply, and `hc update` says how to update it. (#22)
- Adding a Windows machine works when Git's `sh` is on its path, and offers to install a missing core. (#23)
- Machines with long host names can be added. (#27)
- Renaming a machine keeps its agents in the window.

## [0.1.14] - 2026-10-29

### Fixed
- The core starts on older systemd versions, including Ubuntu 22.04 and Debian 11. (#18)

## [0.1.13] - 2026-10-29

### New
- Child terminals end when their parent ends by default. Use `--outlive-parent` to keep them running.
- An installable skill teaches agents when to use `hc` and where to find its manual.
- A connection helper lets you use terminals in Vercel sandboxes. (#10)

## [0.1.12] - 2026-10-26

### Fixed
- Joining a running terminal shows the screen the program is actually using, instead of a stale alternate screen.
- On Windows, SSH connections reuse the desktop core when possible, or explain how to connect to it.
- New Windows terminals pick up changes to your environment, such as an updated `PATH`.
- Checking status no longer starts a core that isn't running.

## [0.1.11] - 2026-10-26

### New
- `hc --skill` prints the agent manual, replacing `--agent-help`.
- Windows releases are signed.

### Fixed
- `hc update` restarts an older running core even when the installed binary is already up to date.
- Programs no longer get duplicate resize reports when a viewer is connected.
- On Windows, connecting over SSH no longer opens extra console windows. (#7, thanks @JJLiebig)
- Windows SSH connections no longer try to use unsupported control sockets. (#4, thanks @JJLiebig)
- Development commands run on Windows. (#1, thanks @JJLiebig)
- Joining a running Windows program preserves its keyboard input mode.
- On Windows, the terminal's folder follows the shell when you change directories.
- Machines added to each other no longer echo events back and forth.
- Busy terminals use less CPU and write their saved state less often.

## [0.1.10] - 2026-10-23

### New
- First public release: run terminals, keep them alive, and let agents start, read and talk to each other, locally or over SSH.

### Fixed
- Machines added to each other list their terminals right away.
- Dropped connections always try to reconnect.
- The agent picker groups finished agents with idle ones.
