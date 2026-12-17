//! What macOS asks about Dogr Backend's reach into protected folders (Desktop, Documents, Downloads, network and
//! removable volumes), so a client can tell a person that a question is waiting and where Full Disk Access is.
//!
//! Nothing here can ask macOS to show a question or answer one: the only sources are tccd's own log lines (read through
//! `log stream`, which needs no privilege) and a silent probe of a file that only Full Disk Access can open. The log
//! format is not an Apple API, so a line that does not parse is ignored and a broken `log` only means no questions are
//! reported; the probe and the folders themselves keep working.

use crate::api::{FolderAccess, FolderQuestion};
use crate::runtime::now_ms;
use std::io;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

/// The code identifier macOS records answers under. Release builds and `scripts/dev-link` builds are signed with it.
const IDENTIFIER: &str = "dev.dogr.backend";
/// A file macOS lets only a program with Full Disk Access open. Opening it asks nothing and shows no question.
const TCC_DATABASE: &str = "/Library/Application Support/com.apple.TCC/TCC.db";
const LOG: &str = "/usr/bin/log";
/// How long one `log stream` runs. It does not notice that its parent is gone, so this bounds an orphan after a kill.
const STREAM_FOR: &str = "10m";
/// A stream that ends sooner than this is broken, so it is not started again at once.
const BROKEN_STREAM: Duration = Duration::from_secs(5);
const BROKEN_RETRY: Duration = Duration::from_secs(60);
const PROBE_EVERY: Duration = Duration::from_secs(5);

/// The folders macOS asks about, one question each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Folder {
    Desktop,
    Documents,
    Downloads,
    NetworkVolumes,
    RemovableVolumes,
}

impl Folder {
    /// The folder a tccd service name is about. None for every other service.
    fn from_service(service: &str) -> Option<Folder> {
        Some(match service.strip_prefix("kTCCServiceSystemPolicy")? {
            "DesktopFolder" => Folder::Desktop,
            "DocumentsFolder" => Folder::Documents,
            "DownloadsFolder" => Folder::Downloads,
            "NetworkVolumes" => Folder::NetworkVolumes,
            "RemovableVolumes" => Folder::RemovableVolumes,
            _ => return None,
        })
    }

    /// The name clients see in `FolderQuestion::folder`.
    fn name(self) -> &'static str {
        match self {
            Folder::Desktop => "desktop",
            Folder::Documents => "documents",
            Folder::Downloads => "downloads",
            Folder::NetworkVolumes => "network_volumes",
            Folder::RemovableVolumes => "removable_volumes",
        }
    }
}

/// What one tccd log line says about Dogr Backend.
#[derive(PartialEq, Eq, Debug)]
enum Signal {
    /// macOS put a question on screen for the program `pid`.
    Asked { folder: Folder, pid: u32 },
    /// The answer was stored, allowed or not: the question is gone.
    Answered(Folder),
}

/// The text of `key` in `text`, up to the next separator tccd uses.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let rest = &text[text.find(key)? + key.len()..];
    Some(&rest[..rest.find([',', '>', '}', ' ']).unwrap_or(rest.len())])
}

/// Read one tccd message. Only questions asked for, and answers stored for, `IDENTIFIER` count.
/// TEST: macos_access.rs[a_question_for_this_program_is_recognised, other_programs_and_other_services_are_ignored]
fn parse(message: &str) -> Option<Signal> {
    let folder = Folder::from_service(field(message, "service=")?)?;
    if message.starts_with("AUTHREQ_PROMPTING") {
        // The responsible process is the one the question is asked for: the holder that runs the terminal.
        let who = message.split("Resp:{").nth(1)?;
        (field(who, "identifier=")? == IDENTIFIER).then_some(())?;
        Some(Signal::Asked { folder, pid: field(who, "pid=")?.parse().ok()? })
    } else if message.starts_with("Publishing <TCCDEvent:") {
        // A change of the stored answer: made by the question, or later by the person in System Settings.
        matches!(field(message, "type=")?, "Create" | "Modify").then_some(())?;
        (field(message, "identifier=")? == IDENTIFIER).then_some(())?;
        Some(Signal::Answered(folder))
    } else {
        None
    }
}

/// A question that has not been answered yet.
struct Question {
    folder: Folder,
    /// The program macOS is asking for. When it is gone the question is too.
    pid: u32,
    since_ms: u64,
}

/// What has been seen so far.
#[derive(Default)]
struct State {
    full_disk_access: Option<bool>,
    /// In the order the questions appeared.
    asking: Vec<Question>,
}

impl State {
    /// Take one line's news. Several programs can ask about the same folder before anybody answers.
    /// TEST: macos_access.rs[an_answer_clears_every_question_about_that_folder]
    fn apply(&mut self, signal: Signal, now_ms: u64) {
        match signal {
            Signal::Asked { folder, pid } => {
                if !self.asking.iter().any(|q| q.folder == folder && q.pid == pid) {
                    self.asking.push(Question { folder, pid, since_ms: now_ms });
                }
            }
            Signal::Answered(folder) => self.asking.retain(|q| q.folder != folder),
        }
    }

    /// Take the result of the Full Disk Access probe. With it on macOS asks nothing more, and a question whose program
    /// has gone is not on screen any longer.
    /// TEST: macos_access.rs[full_disk_access_ends_every_question, a_question_of_a_program_that_is_gone_ends]
    fn probed(&mut self, full_disk_access: Option<bool>, alive: impl Fn(u32) -> bool) {
        self.full_disk_access = full_disk_access;
        if full_disk_access == Some(true) {
            self.asking.clear();
        } else {
            self.asking.retain(|q| alive(q.pid));
        }
    }

    /// What clients see: one question per folder, oldest first.
    fn view(&self, app: &str) -> FolderAccess {
        let mut asking: Vec<FolderQuestion> = Vec::new();
        for q in &self.asking {
            if !asking.iter().any(|a| a.folder == q.folder.name()) {
                asking.push(FolderQuestion { folder: q.folder.name().into(), since_ms: q.since_ms });
            }
        }
        FolderAccess { full_disk_access: self.full_disk_access, asking, app: app.into() }
    }
}

static STATE: Mutex<State> = Mutex::new(State { full_disk_access: None, asking: Vec::new() });
/// The app to add under Full Disk Access. Set once by `start`, which is also what switches the report on.
static APP: OnceLock<String> = OnceLock::new();

fn lock(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|p| p.into_inner())
}

/// Whether this program may open the files only Full Disk Access allows. None when that cannot be told.
fn full_disk_access() -> Option<bool> {
    use io::Read;
    match std::fs::File::open(TCC_DATABASE).and_then(|mut f| f.read(&mut [0u8]).map(drop)) {
        Ok(()) => Some(true),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Some(false),
        Err(_) => None,
    }
}

fn process_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

/// Feed the lines of a `log stream --style ndjson` into `state` until they end. Lines that are not JSON (the header
/// `log` prints first) or not about us are skipped.
/// TEST: macos_access.rs[log_lines_reach_the_state]
async fn pump(lines: impl AsyncBufRead + Unpin, state: &Mutex<State>) {
    let mut lines = lines.lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let signal =
            serde_json::from_str::<serde_json::Value>(&line).ok().and_then(|v| parse(v["eventMessage"].as_str()?));
        if let Some(signal) = signal {
            lock(state).apply(signal, now_ms());
        }
    }
}

/// Keep a `log stream` of tccd's questions about us running. Between two streams there is a gap of a few
/// milliseconds in which a question could go unseen; the probe still tells the person Full Disk Access is off.
async fn watch() {
    let predicate = format!(
        "process == \"tccd\" AND (eventMessage CONTAINS \"AUTHREQ_PROMPTING\" OR eventMessage CONTAINS \"TCCDEvent\") \
         AND eventMessage CONTAINS \"{IDENTIFIER}\""
    );
    loop {
        let started = Instant::now();
        let child = tokio::process::Command::new(LOG)
            .args(["stream", "--style", "ndjson", "--timeout", STREAM_FOR, "--predicate", &predicate])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn();
        if let Ok(mut child) = child
            && let Some(out) = child.stdout.take()
        {
            pump(BufReader::new(out), &STATE).await;
        }
        if started.elapsed() < BROKEN_STREAM {
            tokio::time::sleep(BROKEN_RETRY).await;
        }
    }
}

/// Look at Full Disk Access every few seconds, off the thread that answers requests.
async fn probe() {
    loop {
        let found = tokio::task::spawn_blocking(full_disk_access).await.ok().flatten();
        lock(&STATE).probed(found, process_alive);
        tokio::time::sleep(PROBE_EVERY).await;
    }
}

/// Start watching. Only a core that runs from the Dogr Backend app has an identity macOS keeps answers for, so any
/// other core (a plain binary, a test) reports nothing and starts nothing.
pub fn start() {
    let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else { return };
    let Some(app) = super::macos_bundle::stable_app(&exe) else { return };
    if APP.set(app.to_string_lossy().into_owned()).is_err() {
        return;
    }
    tokio::spawn(watch());
    tokio::spawn(probe());
}

/// What clients see now. None until `start` has found the app.
pub fn current() -> Option<FolderAccess> {
    Some(lock(&STATE).view(APP.get()?))
}

/// Whether `start` found the app, which is when `server.status` carries `folder_access`. `hello` announces it, so a client
/// reads the feature once instead of asking every core what it reports.
pub fn watching() -> bool {
    APP.get().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASKED: &str = "AUTHREQ_PROMPTING: msgID=53057.16609, service=kTCCServiceSystemPolicyDocumentsFolder, \
        subject=Sub:{dev.dogr.backend}Resp:{TCCDProcess: identifier=dev.dogr.backend, pid=75480, auid=502, euid=502, \
        responsible_path=/Users/someone/.local/share/dogr-backend/active/Dogr Backend.app/Contents/MacOS/dogr-backend, \
        binary_path=/Users/someone/.local/share/dogr-backend/active/Dogr Backend.app/Contents/MacOS/dogr-backend},";
    const ANSWERED: &str = "Publishing <TCCDEvent: type=Create, service=kTCCServiceSystemPolicyDocumentsFolder, \
        identifier_type=Bundle ID, identifier=dev.dogr.backend> to 3 subscribers: {\n    477 = \"<TCCDEventSubscriber: \
        token=477, state=Passed, csid=com.apple.chronod>\";\n}";

    #[test]
    fn a_question_for_this_program_is_recognised() {
        assert_eq!(parse(ASKED), Some(Signal::Asked { folder: Folder::Documents, pid: 75480 }));
        assert_eq!(parse(ANSWERED), Some(Signal::Answered(Folder::Documents)));
        // A build outside the app has no `responsible_path`; the identifier is what counts.
        let plain = "AUTHREQ_PROMPTING: msgID=1.2, service=kTCCServiceSystemPolicyRemovableVolumes, \
            subject=Sub:{/Volumes/Disk/dogr-backend}Resp:{TCCDProcess: identifier=dev.dogr.backend, pid=23618, \
            auid=502, euid=502, binary_path=/Volumes/Disk/dogr-backend},";
        assert_eq!(parse(plain), Some(Signal::Asked { folder: Folder::RemovableVolumes, pid: 23618 }));
        let modified = ANSWERED.replace("type=Create", "type=Modify");
        assert_eq!(parse(&modified), Some(Signal::Answered(Folder::Documents)));
    }

    #[test]
    fn other_programs_and_other_services_are_ignored() {
        assert_eq!(parse(&ASKED.replace("identifier=dev.dogr.backend", "identifier=com.example.tool")), None);
        assert_eq!(parse(&ANSWERED.replace("identifier=dev.dogr.backend", "identifier=com.example.tool")), None);
        // Full Disk Access itself is never asked for; the probe reports it.
        assert_eq!(parse(&ANSWERED.replace("DocumentsFolder", "AllFiles")), None);
        assert_eq!(parse(&ASKED.replace("DocumentsFolder", "Camera")), None);
        // A deleted answer (a reset) is not an answer.
        assert_eq!(parse(&ANSWERED.replace("type=Create", "type=Delete")), None);
        assert_eq!(parse("Filtering the log data using \"process == tccd\""), None);
    }

    #[test]
    fn an_answer_clears_every_question_about_that_folder() {
        let mut state = State::default();
        state.apply(Signal::Asked { folder: Folder::Documents, pid: 1 }, 100);
        state.apply(Signal::Asked { folder: Folder::Documents, pid: 2 }, 150);
        state.apply(Signal::Asked { folder: Folder::Documents, pid: 1 }, 160);
        state.apply(Signal::Asked { folder: Folder::Downloads, pid: 1 }, 200);
        // One question per folder, with the time the folder was first asked about.
        let view = state.view("/app");
        assert_eq!(
            view.asking,
            vec![
                FolderQuestion { folder: "documents".into(), since_ms: 100 },
                FolderQuestion { folder: "downloads".into(), since_ms: 200 },
            ]
        );
        state.apply(Signal::Answered(Folder::Documents), 300);
        assert_eq!(state.view("/app").asking.len(), 1);
        state.apply(Signal::Answered(Folder::Downloads), 400);
        assert!(state.view("/app").asking.is_empty());
    }

    #[test]
    fn full_disk_access_ends_every_question() {
        let mut state = State::default();
        state.apply(Signal::Asked { folder: Folder::Desktop, pid: 1 }, 1);
        state.probed(Some(false), |_| true);
        assert_eq!(state.view("/app").asking.len(), 1);
        assert_eq!(state.view("/app").full_disk_access, Some(false));
        state.probed(Some(true), |_| true);
        assert!(state.view("/app").asking.is_empty());
        assert_eq!(state.view("/app").full_disk_access, Some(true));
    }

    #[test]
    fn a_question_of_a_program_that_is_gone_ends() {
        let mut state = State::default();
        state.apply(Signal::Asked { folder: Folder::Desktop, pid: 1 }, 1);
        state.apply(Signal::Asked { folder: Folder::Downloads, pid: 2 }, 2);
        state.probed(None, |pid| pid == 2);
        let view = state.view("/app");
        assert_eq!(view.asking, vec![FolderQuestion { folder: "downloads".into(), since_ms: 2 }]);
        assert_eq!(view.full_disk_access, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn log_lines_reach_the_state() {
        let line = |message: &str| format!("{}\n", serde_json::json!({"eventMessage": message, "processID": 555}));
        let log = format!(
            "Filtering the log data using \"process == tccd\"\n{}{}not json at all\n{}",
            line(ASKED),
            line("AUTHREQ_PROMPTING: service=kTCCServiceSystemPolicyCamera"),
            line(&ANSWERED.replace("DocumentsFolder", "DownloadsFolder")),
        );
        let state = Mutex::new(State::default());
        pump(log.as_bytes(), &state).await;
        // The Documents question is still there; the answer was for Downloads.
        let view = lock(&state).view("/app");
        assert_eq!(view.asking.len(), 1);
        assert_eq!(view.asking[0].folder, "documents");
    }

    #[test]
    fn the_probe_and_the_liveness_check_work_on_this_machine() {
        // Whether this test process has Full Disk Access depends on who runs it, so only "it could be told" is checked.
        assert!(full_disk_access().is_some());
        assert!(process_alive(std::process::id()));
    }
}
