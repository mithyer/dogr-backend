set windows-shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

# Format, clippy here and for Windows, the whole suite: what CI runs on Linux.
check: lint test

# Refresh or check the help reference and command examples (no core is started).
[unix]
docs:
    sh scripts/docs.sh --write

[windows]
docs:
    $env:DGRN_UPDATE_DOCS='1'; cargo test --locked -p dogr-backend --test cli_docs

[unix]
docs-check:
    sh scripts/docs.sh --check

[windows]
docs-check:
    Remove-Item Env:DGRN_UPDATE_DOCS -ErrorAction SilentlyContinue; cargo test --locked -p dogr-backend --test cli_docs

[unix]
test:
    cargo test --locked

# Windows' own ConPTY swallows answers to programs: dgrn's tests need the one it ships.
[windows]
test:
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/fetch-conpty.ps1 -Dest target/debug
    cargo test --locked

# Format and clippy only (seconds once built). Windows is type-checked with zig stubbed.
[unix]
lint:
    cargo fmt --all -- --check
    cargo deny check
    cargo clippy --locked --all-targets -- -D warnings
    PATH="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin:$PATH" AWS_LC_SYS_PREBUILT_NASM=1 ZIG="$PWD/scripts/zig-stub.sh" CC_x86_64_pc_windows_msvc="${CC_x86_64_pc_windows_msvc:-$PWD/scripts/zig-cc-cross.sh}" AR_x86_64_pc_windows_msvc="${AR_x86_64_pc_windows_msvc:-llvm-ar}" CARGO_TARGET_DIR=target/lint-windows cargo clippy --locked --target x86_64-pc-windows-msvc --all-targets -- -D warnings

[windows]
lint:
    cargo fmt --all -- --check
    cargo deny check
    cargo clippy --locked --all-targets -- -D warnings

fmt:
    cargo fmt --all

# After a dependency change: the licenses dgrn carries (`dgrn --licenses`).
[unix]
notices:
    scripts/notices

# Build and install this checkout; running terminals are kept.
[unix]
install:
    sh scripts/install-local.sh

[windows]
install:
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/install-local.ps1

# Before a release: every check, then what changed since the last release, to review by hand.
[unix]
pre-release: check docs-check
    #!/usr/bin/env bash
    set -euo pipefail
    # The last release of this program: older tags are the herdr-core program it was forked from (other binary,
    # other manual), so a tag counts only when its tree has crates/dogr-backend.
    last=""
    for t in $(git tag --merged HEAD --list 'v*' --sort=-v:refname); do
      if git cat-file -e "$t:crates/dogr-backend" 2>/dev/null; then last=$t; break; fi
    done
    if [ -z "$last" ]; then
      echo; echo "No release of dogr-backend yet: nothing to compare with, so read the whole of it."
      echo "review: the agent manual (dgrn --skill, crates/dogr-backend/src/SKILL.md) is new. Read it once."
    else
      echo; echo "Since $last:"; git log --oneline "$last"..HEAD
      echo
      if git diff --quiet "$last"..HEAD -- crates/dogr-backend/src/SKILL.md; then
        echo "review: the agent manual (dgrn --skill, crates/dogr-backend/src/SKILL.md) is unchanged since $last. Does it still match the changes above?"
      else
        echo "review: the agent manual (dgrn --skill) changed since $last. Read it once more."
      fi
    fi
    echo "review: README.md and docs/ describe the changes above."
    echo "review: skills/dogr-backend/SKILL.md only says when to use dgrn; change it only if that changed."

# Bump the version, refresh the schema snapshots, commit. Tags nothing.
[unix]
release-prepare version:
    @printf '%s\n' "{{version}}" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-d[0-9]+)?$' || { echo "error: version must look like 0.1.5 or 0.1.23-d5, no v"; exit 1; }
    @awk 'index($0, "## [{{version}}] - ") == 1 { found = 1 } END { exit !found }' CHANGELOG.md || { echo "error: write release notes in CHANGELOG.md under ## [{{version}}] - YYYY-MM-DD first"; exit 1; }
    @[ -z "$(git status --porcelain)" ] || { echo "error: working tree must be clean"; exit 1; }
    @[ "$(git branch --show-current)" = master ] || { echo "error: release from master"; exit 1; }
    git fetch origin master --tags
    @git merge-base --is-ancestor origin/master HEAD || { echo "error: behind origin/master"; exit 1; }
    @! git rev-parse -q --verify "refs/tags/v{{version}}" >/dev/null || { echo "error: v{{version}} already exists"; exit 1; }
    sed -i.bak 's/^version = ".*"/version = "{{version}}"/' crates/dogr-backend/Cargo.toml && rm -f crates/dogr-backend/Cargo.toml.bak
    sed -i.bak '/^name = "dogr-backend"$/ { n; s/^version = ".*"$/version = "{{version}}"/; }' Cargo.lock && rm -f Cargo.lock.bak
    DGRN_UPDATE_SCHEMA=1 cargo test --locked -p dogr-backend --test m0
    cp schema/dgrn.openrpc.json schema/released.openrpc.json
    just check
    git add Cargo.lock crates/dogr-backend/Cargo.toml schema
    git commit -m "chore: release {{version}}"
    @echo "v{{version}} prepared. Review it, then: just release-publish {{version}}"

# With `local` as the second word the macOS packages are built, signed and notarized on this Mac instead of waiting for
# GitHub's macOS machines, and the release is made from here (scripts/release-local says what it needs).
#
# Push master, wait for its CI to pass, then push the tag (starts the release). Red CI publishes nothing.
[unix]
release-publish version macos="github":
    @case "{{macos}}" in github|local) ;; *) echo "error: build macOS on github or local, not {{macos}}"; exit 1 ;; esac
    @[ -z "$(git status --porcelain)" ] || { echo "error: working tree must be clean"; exit 1; }
    @grep -q '^version = "{{version}}"' crates/dogr-backend/Cargo.toml || { echo "error: this checkout is not {{version}}; run just release-prepare {{version}}"; exit 1; }
    @! git rev-parse -q --verify "refs/tags/v{{version}}" >/dev/null || { echo "error: v{{version}} already exists"; exit 1; }
    git push origin HEAD:master
    @[ "{{macos}}" = github ] || scripts/release-local build HEAD
    @sha="$(git rev-parse HEAD)"; run=""; \
    for _ in $(seq 60); do \
        run="$(gh run list --workflow ci --commit "$sha" --json databaseId -q '.[0].databaseId')"; \
        [ -n "$run" ] && break; sleep 5; \
    done; \
    [ -n "$run" ] || { echo "error: no CI run for $sha"; exit 1; }; \
    gh run watch "$run" --exit-status --interval 30 || { echo "error: CI failed; nothing published"; exit 1; }
    @if [ "{{macos}}" = local ]; then scripts/release-local publish HEAD; else \
        git tag v{{version}} && git push origin v{{version}} && \
        echo "v{{version}} tagged: the release workflow builds and publishes it"; \
    fi
