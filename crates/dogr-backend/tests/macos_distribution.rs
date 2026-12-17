//! macOS release orchestration, without production identities or credentials.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

#[test]
fn calendar_and_reminder_descriptions_cover_macos_13_and_14() {
    let plist = include_str!("../../../distribution/macos-Info.plist");
    for service in ["Calendars", "Reminders"] {
        for access in ["", "FullAccess"] {
            assert!(plist.contains(&format!("<key>NS{service}{access}UsageDescription</key>")));
        }
    }
}

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = common::test_tmp().join(format!(
            "dgrn-macos-distribution-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        Self { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn stub(s: &Scratch, name: &str, body: &str) {
    let path = s.root.join("tools").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("#!/bin/sh\nprintf '%s\\n' \"{name} $*\" >> \"$CALLS\"\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn script(s: &Scratch, name: &str, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Command {
    let mut cmd = Command::new("bash");
    cmd.arg(format!("{ROOT}/scripts/{name}"))
        .args(args)
        .env("PATH", format!("{}:{}", s.root.join("tools").display(), std::env::var("PATH").unwrap()))
        .env("CALLS", s.root.join("calls"))
        .env_remove("APPLE_CERTIFICATE_P12")
        .env_remove("APPLE_CERTIFICATE_PASSWORD");
    cmd
}

/// Apple documents `CFBundleVersion` as digits and periods only, so a fork build such as `0.1.23-d5` is `0.1.23.5`
/// there; the text a person reads (`CFBundleShortVersionString`) keeps the full version.
// TEST-FOR: scripts/mac-bundle and crates/dogr-backend/build.rs (which does the same for the embedded copy, checked
// by `executable_has_bound_core_identity_and_usage_descriptions` in macos.rs)
#[test]
fn the_bundle_version_is_digits_and_periods_even_for_a_fork_build() {
    for (version, build) in [("0.1.23-d5", "0.1.23.5"), ("0.1.23", "0.1.23")] {
        let s = Scratch::new();
        let bin = s.root.join("dogr-backend");
        std::fs::write(&bin, format!("#!/bin/sh\necho 'dgrn {version}'\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let app = s.root.join("Dogr Backend.app");
        let out = script(&s, "mac-bundle", [bin, app.clone()]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains(&format!("<key>CFBundleVersion</key><string>{build}</string>")), "{plist}");
        assert!(plist.contains(&format!("<key>CFBundleShortVersionString</key><string>{version}</string>")), "{plist}");
    }
}

/// The development linker signs the core binary with the local `dgrn-dev` certificate, so macOS sees one program
/// across rebuilds, and only when asked (`DGRN_DEV_KEYCHAIN` names an existing keychain). Anything else, and every
/// other output, links as usual.
// TEST-FOR: scripts/dev-link (scripts/dev-sign-setup makes the certificate; its real signing is checked by hand)
#[test]
fn the_dev_linker_signs_only_the_core_binary_and_only_when_asked() {
    let s = Scratch::new();
    for name in ["cc", "security", "codesign"] {
        stub(&s, name, "exit 0");
    }
    let keychain = s.root.join("dgrn-dev.keychain-db");
    std::fs::write(&keychain, "").unwrap();
    // One link as rustc runs it (`-o <path>` as two arguments); returns every call recorded so far.
    let link = |out: &str, keychain: Option<&std::path::Path>| {
        let mut cmd = script(&s, "dev-link", ["-arch", "arm64", "-o", out, "a.o"]);
        match keychain {
            Some(k) => cmd.env("DGRN_DEV_KEYCHAIN", k),
            None => cmd.env_remove("DGRN_DEV_KEYCHAIN"),
        };
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        std::fs::read_to_string(s.root.join("calls")).unwrap_or_default()
    };
    let signed = |calls: &str| calls.lines().filter(|l| l.starts_with("codesign ")).count();

    // Not asked: the link happens, nothing is signed.
    let calls = link("deps/dogr_backend-1a2b", None);
    assert!(calls.contains("cc -arch arm64 -o deps/dogr_backend-1a2b a.o"), "{calls}");
    assert_eq!(signed(&calls), 0, "{calls}");

    // Asked, but another output (an integration test, a build script): linked, not signed.
    let calls = link("deps/macos-9f9f", Some(&keychain));
    assert_eq!(signed(&calls), 0, "{calls}");

    // Asked, the core binary: signed once, with the fixed identifier the client's requirement names.
    let calls = link("deps/dogr_backend-1a2b", Some(&keychain));
    assert_eq!(signed(&calls), 1, "{calls}");
    let line = calls.lines().find(|l| l.starts_with("codesign ")).unwrap();
    assert!(line.contains("--sign dgrn-dev") && line.contains("--identifier dev.dogr.backend"), "{line}");
    assert!(line.contains(&format!("--keychain {}", keychain.display())), "{line}");
    assert!(line.ends_with("deps/dogr_backend-1a2b"), "{line}");

    // The layout of the newer cargo (Rust 1.100): the core binary links to `build/<package>/<hash>/out/dogr_backend`,
    // with no hash on the name. This was skipped once, so a build was signed ad-hoc while the setup looked done.
    let calls = link("build/dogr-backend/1a2b/out/dogr_backend", Some(&keychain));
    assert_eq!(signed(&calls), 2, "{calls}");
    assert!(
        calls.lines().filter(|l| l.starts_with("codesign ")).last().unwrap().ends_with("out/dogr_backend"),
        "{calls}"
    );
    // A build script of the same package is still only linked.
    let calls = link("build/dogr-backend/1a2b/out/build_script_build", Some(&keychain));
    assert_eq!(signed(&calls), 2, "{calls}");
}

#[test]
fn mac_sign_uses_runtime_and_entitlements_even_for_ad_hoc_builds() {
    let s = Scratch::new();
    stub(&s, "codesign", "exit 0");
    std::fs::create_dir_all(s.root.join("dogr-backend/Contents/MacOS")).unwrap();
    let out = script(&s, "mac-sign", [s.root.join("dogr-backend")]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let calls = std::fs::read_to_string(s.root.join("calls")).unwrap();
    assert!(calls.contains("--options runtime"), "{calls}");
    assert!(calls.contains("--entitlements ") && calls.contains("macos-entitlements.plist"), "{calls}");
    assert!(calls.contains("--identifier dev.dogr.backend"), "{calls}");
    assert!(calls.contains("--verify --strict"), "{calls}");
    let lines: Vec<_> = calls.lines().collect();
    assert!(lines[0].ends_with("/Contents/MacOS/dogr-backend"), "nested executable first: {calls}");
    assert!(lines[1].ends_with("/dogr-backend"), "then bundle: {calls}");
}

#[test]
fn release_archive_binaries_verify_independently() {
    let s = Scratch::new();
    let bin = s.root.join("dogr-backend");
    let app = s.root.join("Dogr Backend.app");
    std::fs::copy(env!("CARGO_BIN_EXE_dogr-backend"), &bin).unwrap();
    if !cfg!(target_os = "macos") {
        // Model resource sealing: an executable copied out of a signed bundle
        // fails verification until signed again as a standalone target.
        stub(
            &s,
            "codesign",
            "for last; do :; done\ncase $1 in --force) if [ -d \"$last/Contents\" ]; then echo sealed > \"$last/Contents/MacOS/dogr-backend\"; else echo standalone > \"$last\"; fi ;; --verify) if [ -f \"$last\" ]; then grep -q standalone \"$last\"; fi ;; esac",
        );
    }
    let archive = s.root.join("release.tar.gz");
    for (name, args) in [
        ("mac-bundle", vec![bin.clone(), app.clone()]),
        ("mac-sign", vec![app.clone()]),
        ("mac-sign", vec![bin]),
        ("package", vec![app, archive.clone()]),
    ] {
        let out = script(&s, name, args).output().unwrap();
        assert!(out.status.success(), "{name}: {out:?}");
    }
    let extracted = s.root.join("extracted");
    std::fs::create_dir(&extracted).unwrap();
    assert!(Command::new("tar").arg("-xzf").arg(archive).arg("-C").arg(&extracted).status().unwrap().success());
    let standalone = s.root.join("bare-dogr-backend");
    std::fs::rename(extracted.join("dogr-backend"), &standalone).unwrap();
    for path in [extracted.join("Dogr Backend.app"), standalone] {
        let out = Command::new("codesign")
            .args(["--verify", "--strict"])
            .arg(&path)
            .env("PATH", format!("{}:{}", s.root.join("tools").display(), std::env::var("PATH").unwrap()))
            .env("CALLS", s.root.join("calls"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{}: {out:?}", path.display());
    }
}

#[test]
fn production_signing_covers_both_release_targets() {
    let workflow = std::fs::read_to_string(format!("{ROOT}/.github/workflows/release.yml")).unwrap();
    for target in ["Dogr Backend.app", "dogr-backend"] {
        for script in ["mac-sign", "mac-notarize"] {
            assert!(workflow.contains(&format!("scripts/{script} 'target/${{{{ matrix.target }}}}/release/{target}'")));
        }
    }
    for bundle in [false, true] {
        let s = Scratch::new();
        if bundle {
            std::fs::create_dir_all(s.root.join("dogr-backend/Contents/MacOS")).unwrap();
        } else {
            std::fs::write(s.root.join("dogr-backend"), "standalone").unwrap();
        }
        stub(&s, "codesign", "exit 0");
        stub(
            &s,
            "security",
            "case $1 in list-keychains) if [ $# = 3 ]; then echo '\"/test/login.keychain-db\"'; fi ;; find-identity) echo '1) ABCDEF \"Developer ID Application: Test\"' ;; esac",
        );
        let out = script(&s, "mac-sign", [s.root.join("dogr-backend")])
            .env("APPLE_CERTIFICATE_P12", "dGVzdA==")
            .env("APPLE_CERTIFICATE_PASSWORD", "test-password")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let calls = std::fs::read_to_string(s.root.join("calls")).unwrap();
        let signs: Vec<_> = calls.lines().filter(|line| line.starts_with("codesign --force")).collect();
        assert_eq!(signs.len(), if bundle { 2 } else { 1 }, "{calls}");
        for sign in signs {
            for option in
                ["--timestamp", "--options runtime", "--entitlements", "--identifier dev.dogr.backend", "--sign ABCDEF"]
            {
                assert!(sign.contains(option), "{sign}");
            }
        }
        assert!(calls.contains("codesign --verify --strict"), "{calls}");
        assert!(calls.contains("security delete-keychain"), "{calls}");
    }
}

#[test]
fn advertised_personal_information_has_runtime_entitlements() {
    let entitlements = std::fs::read_to_string(format!("{ROOT}/distribution/macos-entitlements.plist")).unwrap();
    for key in ["addressbook", "calendars", "photos-library"] {
        assert!(entitlements.contains(&format!("com.apple.security.personal-information.{key}</key><true/>")));
    }
}

#[test]
fn notarization_requires_acceptance_before_gatekeeper_assessment() {
    for (accepted, bundle) in [(true, true), (false, true), (true, false), (false, false)] {
        let s = Scratch::new();
        if bundle {
            std::fs::create_dir_all(s.root.join("dogr-backend/Contents")).unwrap();
        } else {
            std::fs::write(s.root.join("dogr-backend"), "standalone").unwrap();
        }
        stub(&s, "codesign", "case $* in *-dvv*) echo 'Authority=Developer ID Application: Test' >&2 ;; esac");
        stub(&s, "ditto", "exit 0");
        stub(&s, "spctl", "exit 0");
        stub(
            &s,
            "xcrun",
            "case $2 in submit) printf '{\"id\":\"test-id\",\"status\":\"%s\"}\\n' \"$NOTARY_STATUS\" ;; log) for last; do :; done; echo '{}' > \"$last\" ;; esac",
        );
        let out = script(&s, "mac-notarize", [s.root.join("dogr-backend")])
            .env("APPLE_API_KEY", "test-private-key")
            .env("APPLE_API_KEY_ID", "test-key-id")
            .env("APPLE_API_ISSUER", "test-issuer")
            .env("NOTARY_STATUS", if accepted { "Accepted" } else { "Invalid" })
            .output()
            .unwrap();
        assert_eq!(out.status.success(), accepted, "{out:?}");
        let calls = std::fs::read_to_string(s.root.join("calls")).unwrap();
        assert!(calls.contains("notarytool submit") && calls.contains("--wait"), "{calls}");
        assert_eq!(calls.contains("spctl --assess --type execute"), accepted && bundle, "{calls}");
        assert_eq!(
            calls.contains("spctl --assess --type open --context context:primary-signature"),
            accepted && !bundle,
            "{calls}"
        );
        assert_eq!(calls.contains("stapler staple"), accepted && bundle, "{calls}");
        assert_eq!(calls.contains("stapler validate"), accepted && bundle, "{calls}");
        assert_eq!(calls.contains("notarytool log test-id"), !accepted, "{calls}");
    }
}

#[test]
fn gatekeeper_assessment_waits_for_a_fresh_ticket() {
    for (passes_on, success) in [(3, true), (99, false)] {
        let s = Scratch::new();
        std::fs::write(s.root.join("dogr-backend"), "standalone").unwrap();
        stub(&s, "codesign", "case $* in *-dvv*) echo 'Authority=Developer ID Application: Test' >&2 ;; esac");
        stub(&s, "ditto", "exit 0");
        stub(&s, "sleep", "exit 0");
        stub(&s, "spctl", &format!("[ \"$(grep -c '^spctl' \"$CALLS\")\" -ge {passes_on} ]"));
        stub(&s, "xcrun", "printf '{\"id\":\"test-id\",\"status\":\"Accepted\"}\\n'");
        let out = script(&s, "mac-notarize", [s.root.join("dogr-backend")])
            .env("APPLE_API_KEY", "test-private-key")
            .env("APPLE_API_KEY_ID", "test-key-id")
            .env("APPLE_API_ISSUER", "test-issuer")
            .output()
            .unwrap();
        assert_eq!(out.status.success(), success, "{out:?}");
        let calls = std::fs::read_to_string(s.root.join("calls")).unwrap();
        assert_eq!(calls.lines().filter(|l| l.starts_with("spctl")).count(), if success { 3 } else { 40 }, "{calls}");
    }
}
