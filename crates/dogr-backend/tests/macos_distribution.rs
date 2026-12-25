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

/// A minimal thin 64-bit Mach-O: the header, one unrelated load command, then `LC_UUID` when `uuid` is given.
fn mach_o(cpu: u32, uuid: Option<[u8; 16]>) -> Vec<u8> {
    const LC_UUID: u32 = 0x1b;
    const LC_SOURCE_VERSION: u32 = 0x2a;
    let mut commands: Vec<u8> = [LC_SOURCE_VERSION, 16, 0, 0].iter().flat_map(|n| n.to_le_bytes()).collect();
    if let Some(uuid) = uuid {
        commands.extend([LC_UUID, 24].iter().flat_map(|n| n.to_le_bytes()));
        commands.extend(uuid);
    }
    let count = 1 + u32::from(uuid.is_some());
    let header = [0xfeed_facf, cpu, 0, 2, count, commands.len() as u32, 0, 0];
    header.iter().flat_map(|n| n.to_le_bytes()).chain(commands).chain(*b"the rest").collect()
}

/// Every build signed as `dev.dogr.backend` has the same executable UUID per architecture. macOS remembers one UUID
/// per identifier for its Local Network rules, so an old copy that still runs (`versions/slot-N`) with another UUID
/// made the installed one lose the local network for seconds whenever macOS rebuilt those rules.
/// The values are written out here on purpose: changing them brings that fault back for everybody who updates.
// TEST-FOR: scripts/mac-uuid
#[test]
fn every_build_gets_the_same_uuid_for_its_architecture() {
    let s = Scratch::new();
    let bin = s.root.join("dogr-backend");
    let run = |content: &[u8]| {
        std::fs::write(&bin, content).unwrap();
        let out = Command::new("python3").arg(format!("{ROOT}/scripts/mac-uuid")).arg(&bin).output().unwrap();
        (out.status.success(), std::fs::read(&bin).unwrap())
    };
    let (arm64, x86_64) = (0x0100_000c, 0x0100_0007);
    for (cpu, uuid) in [(arm64, ARM64_UUID), (x86_64, X86_64_UUID)] {
        // Two builds with different UUIDs end up the same, and nothing but the UUID changes.
        for linked in [[0x11; 16], [0x22; 16]] {
            let (ok, bytes) = run(&mach_o(cpu, Some(linked)));
            assert!(ok);
            assert_eq!(bytes, mach_o(cpu, Some(uuid.to_be_bytes())));
        }
    }
    // Anything it cannot set stops the release instead of shipping a build with a UUID of its own.
    for content in [mach_o(arm64, None), mach_o(7, Some([0x11; 16])), b"#!/bin/sh\n".to_vec()] {
        let (ok, bytes) = run(&content);
        assert!(!ok);
        assert_eq!(bytes, content, "a refused file is left alone");
    }
}

/// The UUIDs `scripts/mac-uuid` writes.
const ARM64_UUID: u128 = 0x4d5c2e0a_7b1f_4c36_9e52_d0672b8a41f3;
const X86_64_UUID: u128 = 0x4d5c2e0a_7b1f_4c36_9e52_d0672b8a41f4;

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
    for name in ["cc", "security", "codesign", "python3"] {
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
    // It carries the identifier, so it needs the shared UUID too, set before the signature covers it.
    let lines: Vec<_> = calls.lines().collect();
    let uuid = lines.iter().position(|l| l.starts_with("python3 ")).expect("no UUID set");
    assert!(lines[uuid].ends_with("/mac-uuid deps/dogr_backend-1a2b"), "{calls}");
    assert!(lines[uuid + 1..].iter().any(|l| l.starts_with("codesign ")), "UUID before the signature: {calls}");

    // The layout of the newer cargo (Rust 1.100): the core binary links to `build/<package>/<hash>/out/dogr_backend`,
    // with no hash on the name. This was skipped once, so a build was signed ad-hoc while the setup looked done.
    let calls = link("build/dogr-backend/1a2b/out/dogr_backend", Some(&keychain));
    assert_eq!(signed(&calls), 2, "{calls}");
    assert!(calls.lines().rfind(|l| l.starts_with("codesign ")).unwrap().ends_with("out/dogr_backend"), "{calls}");
    // A build script of the same package is still only linked.
    let calls = link("build/dogr-backend/1a2b/out/build_script_build", Some(&keychain));
    assert_eq!(signed(&calls), 2, "{calls}");
}

#[test]
fn mac_sign_uses_runtime_and_entitlements_even_for_ad_hoc_builds() {
    let s = Scratch::new();
    stub(&s, "codesign", "exit 0");
    stub(&s, "python3", "exit 0");
    std::fs::create_dir_all(s.root.join("dogr-backend/Contents/MacOS")).unwrap();
    let out = script(&s, "mac-sign", [s.root.join("dogr-backend")]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let calls = std::fs::read_to_string(s.root.join("calls")).unwrap();
    assert!(calls.contains("--options runtime"), "{calls}");
    assert!(calls.contains("--entitlements ") && calls.contains("macos-entitlements.plist"), "{calls}");
    assert!(calls.contains("--identifier dev.dogr.backend"), "{calls}");
    assert!(calls.contains("--verify --strict"), "{calls}");
    let lines: Vec<_> = calls.lines().collect();
    assert!(
        lines[0].starts_with("python3 ")
            && lines[0].contains("/mac-uuid ")
            && lines[0].ends_with("/MacOS/dogr-backend"),
        "the UUID before any signature: {calls}"
    );
    assert!(lines[1].ends_with("/Contents/MacOS/dogr-backend"), "nested executable first: {calls}");
    assert!(lines[2].ends_with("/dogr-backend"), "then bundle: {calls}");
}

#[test]
fn release_archive_binaries_verify_independently() {
    let s = Scratch::new();
    let bin = s.root.join("dogr-backend");
    let app = s.root.join("Dogr Backend.app");
    std::fs::copy(env!("CARGO_BIN_EXE_dogr-backend"), &bin).unwrap();
    if !cfg!(target_os = "macos") {
        stub(&s, "python3", "exit 0"); // The binary is no Mach-O here.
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
        #[cfg(target_os = "macos")]
        {
            let exe = if path.is_dir() { path.join("Contents/MacOS/dogr-backend") } else { path };
            let out = Command::new("dwarfdump").arg("--uuid").arg(&exe).output().unwrap();
            let shown = String::from_utf8_lossy(&out.stdout).replace('-', "").to_lowercase();
            let uuid = if cfg!(target_arch = "aarch64") { ARM64_UUID } else { X86_64_UUID };
            assert!(shown.contains(&format!("{uuid:032x}")), "{}: {shown}", exe.display());
        }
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
        stub(&s, "python3", "exit 0");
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
