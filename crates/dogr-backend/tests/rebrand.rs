#![cfg(unix)]
//! `scripts/rebrand.py`, the mechanical rename that turns pristine upstream code into this fork.
//! It runs on scratch git repositories holding a few upstream-shaped files; nothing here
//! touches the real tree. Needs `python3` and `git`, like tests/distribution.rs.

mod common;

use common::test_tmp;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/rebrand.py");

/// A scratch git repository, removed when dropped.
struct Repo(PathBuf);

impl Repo {
    /// Writes `files` (path, text), then stages them: `git ls-files` and `git mv` need no commit.
    fn new(files: &[(&str, &str)]) -> Repo {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = test_tmp().join(format!("dgrn-rebrand-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        for args in [&["init", "-q"][..], &["add", "-A"]] {
            assert!(Command::new("git").args(args).current_dir(&dir).status().unwrap().success());
        }
        Repo(dir)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    /// Runs the script here with `args`, feeding `stdin`.
    fn rebrand(&self, args: &[&str], stdin: &str) -> Output {
        rebrand(&self.0, args, stdin)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rebrand(dir: &Path, args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new("python3")
        .arg(SCRIPT)
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 is installed");
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn the_named_paths_move_and_the_names_inside_files_change() {
    let r = Repo::new(&[
        (
            "crates/herdr-core/src/a.rs",
            "env(\"HC_SESSION\"); // hc_missing, ssh, archc, an hc, \"\\nhc ls\"\n\
             Herdr Core dev.herdr.core herdr_core herdr-core WINDOWS_HC\n\
             herdrdev/herdr-core herdr-core/1 dogr-hc\n",
        ),
        ("skills/herdr-core/SKILL.md", "hc ls\n"),
        ("schema/hc.openrpc.json", "{\"hc\": 1}\n"),
    ]);
    let out = r.rebrand(&[], "");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // Underscores do not glue a name to its neighbours, so `hc_missing` follows the rename;
    // `ssh` and `archc` are not the word `hc` and stay.
    assert_eq!(
        r.read("crates/dogr-backend/src/a.rs"),
        "env(\"DGRN_SESSION\"); // dgrn_missing, ssh, archc, a dgrn, \"\\ndgrn ls\"\n\
         Dogr Backend dev.dogr.backend dogr_backend dogr-backend WINDOWS_DGRN\n\
         herdrdev/herdr-core herdr-core/1 dogr-hc\n"
    );
    assert_eq!(r.read("skills/dogr-backend/SKILL.md"), "dgrn ls\n");
    assert_eq!(r.read("schema/dgrn.openrpc.json"), "{\"dgrn\": 1}\n");
    assert!(!r.0.join("crates/herdr-core").exists());
}

#[test]
fn history_and_frozen_files_keep_their_names() {
    let text = "hc and herdr-core, as written then\n";
    let r = Repo::new(&[
        ("crates/herdr-core/a.rs", "hc\n"),
        ("CHANGELOG.md", text),
        ("schema/released.openrpc.json", text),
        ("vendor/ghostty/x.c", text),
    ]);
    assert!(r.rebrand(&[], "").status.success());
    for name in ["CHANGELOG.md", "schema/released.openrpc.json", "vendor/ghostty/x.c"] {
        assert_eq!(r.read(name), text, "{name}");
    }
}

#[test]
fn a_file_with_windows_line_endings_keeps_them() {
    let r = Repo::new(&[("crates/herdr-core/a.ps1", "hc one\r\nhc two\r\n")]);
    assert!(r.rebrand(&[], "").status.success());
    assert_eq!(r.read("crates/dogr-backend/a.ps1"), "dgrn one\r\ndgrn two\r\n");
}

#[test]
fn a_left_over_target_folder_stops_the_script_before_it_changes_anything() {
    let r = Repo::new(&[("crates/herdr-core/a.rs", "HC_SESSION\n")]);
    // What a branch switch leaves on macOS: the target folder, holding only an untracked file.
    std::fs::create_dir_all(r.0.join("crates/dogr-backend")).unwrap();
    std::fs::write(r.0.join("crates/dogr-backend/.DS_Store"), "").unwrap();
    let out = r.rebrand(&[], "");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("left over"));
    // Going on would have rewritten the old folder in place and committed a broken tree.
    assert_eq!(r.read("crates/herdr-core/a.rs"), "HC_SESSION\n");
}

#[test]
fn a_patch_keeps_its_mail_headers_and_the_diffs_of_skipped_files() {
    let patch = format!(
        "From {} Mon Sep 17 00:00:00 2001\nFrom: hc dev <hc@example.com>\nDate: Mon, 1 Jan 2024 00:00:00 +0000\n\
         Subject: [PATCH] fix hc in herdr-core\n\nbody hc\n---\n\
         diff --git a/CHANGELOG.md b/CHANGELOG.md\n@@ -1 +1 @@\n-hc old\n+hc new\n\
         diff --git a/crates/herdr-core/a.rs b/crates/herdr-core/a.rs\n@@ -1 +1 @@\n-use HC_SESSION; // hc\n+x\n",
        "a".repeat(40)
    );
    let out = rebrand(&test_tmp(), &["--filter"], &patch);
    assert!(out.status.success());
    let got = String::from_utf8(out.stdout).unwrap();
    // The commit message and ordinary diffs follow the rename; the author line and the skipped file do not.
    assert!(got.contains("From: hc dev <hc@example.com>\n"), "{got}");
    assert!(got.contains("Subject: [PATCH] fix dgrn in dogr-backend\n\nbody dgrn\n"), "{got}");
    assert!(got.contains("diff --git a/CHANGELOG.md b/CHANGELOG.md\n@@ -1 +1 @@\n-hc old\n+hc new\n"), "{got}");
    assert!(got.contains("diff --git a/crates/dogr-backend/a.rs b/crates/dogr-backend/a.rs\n"), "{got}");
    assert!(got.contains("-use DGRN_SESSION; // dgrn\n"), "{got}");
}
