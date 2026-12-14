#!/bin/sh
# Installs dogr-backend (dgrn), or updates it:
#
#   sh install.sh
#
# Into ~/.local/bin/dogr-backend, with `dgrn` beside it only if no `dgrn` exists
# (some window managers ship one). A dgrn that is already there is swapped
# the planned way (dgrn update --from): running terminals keep running. One
# from a package manager is left to it. DGRN_VERSION=0.2.0 picks a version;
# DGRN_RELEASES_URL names another release service (the default is this repository's
# releases page), laid out like a GitHub releases page: https://github.com/<owner>/<repo>/releases.
# Keep the default in step with DEFAULT_URL in crates/dogr-backend/src/releases.rs.
set -eu

releases=${DGRN_RELEASES_URL:-https://github.com/mithyer/dogr-backend/releases}
bin=${DGRN_INSTALL_DIR:-$HOME/.local/bin}

say() { printf '%s\n' "$*"; }
fail() { say "dgrn: $*" >&2; exit 1; }
need() { command -v "$1" >/dev/null 2>&1 || fail "needs $1"; }
need curl
need tar

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  *) fail "dgrn runs on Linux and macOS for now" ;;
esac
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  arm64 | aarch64) arch=aarch64 ;;
  *) fail "no build for $(uname -m)" ;;
esac
target="$os-$arch"

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp" "$bin/dogr-backend.staged"' EXIT

# Keep this layout in step with crates/dogr-backend/src/releases.rs.
manifest="$releases/latest/download/manifest.json"
[ -n "${DGRN_VERSION:-}" ] && manifest="$releases/download/v$DGRN_VERSION/manifest.json"
curl -fsSL "$manifest" -o "$tmp/manifest.json" || fail "cannot reach $manifest"
# Read without jq: the manifest is flat enough for sed once spaces are gone.
flat=$(tr -d '\n ' < "$tmp/manifest.json")
entry=$(printf '%s' "$flat" | sed -n "s/.*\"$target\":{\([^}]*\)}.*/\1/p")
url=$(printf '%s' "$entry" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
want=$(printf '%s' "$entry" | sed -n 's/.*"sha256":"\([^"]*\)".*/\1/p')
version=$(printf '%s' "$flat" | sed -n 's/^{"version":"\([^"]*\)".*/\1/p')
[ -n "$url" ] && [ -n "$want" ] || fail "no build for $target in $manifest"

# Tells the release server's download counter a new install from an update;
# the file is the same either way. Only plain URLs on the release server in
# use are marked: one with a query or fragment (a mirror's signed URL) is
# fetched exactly as the manifest gives it.
src=install
if [ -x "$bin/dogr-backend" ]; then src=update; fi
case $url in
  *[?#]*) download=$url ;;
  "$releases"/*) download="$url?src=$src" ;;
  *) download=$url ;;
esac
curl -fsSL "$download" -o "$tmp/dgrn.tar.gz" || fail "download failed: $url"
[ "$(sha256 "$tmp/dgrn.tar.gz")" = "$want" ] || fail "the download is damaged (checksum mismatch); try again"
tar -xzf "$tmp/dgrn.tar.gz" -C "$tmp"
core=$tmp/dogr-backend
if ! "$core" --version >/dev/null 2>&1; then
  # A noexec mount under the temp dir fails the check with EACCES, which is
  # not "cannot run here": stage on the destination filesystem and re-check.
  mkdir -p "$bin"
  core=$bin/dogr-backend.staged
  cp "$tmp/dogr-backend" "$core" && chmod 755 "$core" || fail "cannot stage dgrn in $bin"
  "$core" --version >/dev/null 2>&1 || fail "the downloaded dgrn does not run on this machine"
fi
# App completion must converge even before the first bundled release exists.
if [ "${DGRN_BUNDLE_ONLY:-0}" = 1 ] && [ ! -x "$tmp/Dogr Backend.app/Contents/MacOS/dogr-backend" ]; then
  exit 0
fi
mkdir -p "$bin"

bundle=0
if [ "$os" = macos ] && [ "$(id -u)" != 0 ]; then
  case "$bin" in "$HOME"/*) bundle=1 ;; esac
fi
if [ "$bundle" = 1 ] && [ -x "$tmp/Dogr Backend.app/Contents/MacOS/dogr-backend" ]; then
  action=installed
  [ ! -x "$bin/dogr-backend" ] || action=updated
  bundled="$tmp/Dogr Backend.app/Contents/MacOS/dogr-backend"
  if [ "$action" = updated ]; then
    installed=$("$bin/dogr-backend" --version)
    candidate=$("$bundled" --version)
    awk -v old="$installed" -v new="$candidate" 'BEGIN {
      sub(/^dgrn /, "", old); sub(/^dgrn /, "", new)
      split(old, a, /[.-]/); split(new, b, /[.-]/)
      for (i=1; i<=3; i++) { if (a[i]+0 > b[i]+0) exit 1; if (a[i]+0 < b[i]+0) exit 0 }
    }' || fail "$candidate is older than $installed; use dgrn update --from with --force to downgrade"
  fi
  /usr/bin/codesign --verify --strict -R '=identifier "dev.dogr.backend"' "$tmp/Dogr Backend.app" || fail "not a dogr-backend release"
  "$bundled" --dgrn-install-bundle "$bundled" "$bin/dogr-backend" || fail "installing Dogr Backend.app failed"
  # A fresh install must not start a core (especially not a system/root core).
  if [ "$action" = updated ]; then
    "$bin/dogr-backend" server restart >/dev/null || fail "restarting the core failed"
  fi
  say "dgrn $version $action as Dogr Backend.app. Recreate pre-update terminals if macOS privacy access is broken; running terminals were kept."
elif [ -x "$bin/dogr-backend" ]; then
  # Swapped the planned way, so its terminals keep running.
  "$bin/dogr-backend" update --from "$core" >/dev/null || fail "updating $bin/dogr-backend failed (see above)"
  say "dgrn updated to $version."
else
  cp "$core" "$bin/dogr-backend.new"
  chmod 755 "$bin/dogr-backend.new"
  mv -f "$bin/dogr-backend.new" "$bin/dogr-backend"
  say "dgrn $version installed into $bin/dogr-backend."
fi
if ! command -v dgrn >/dev/null 2>&1 && [ ! -e "$bin/dgrn" ]; then
  ln -s dogr-backend "$bin/dgrn"
fi

case ":$PATH:" in
  *":$bin:"*) ;;
  *) say "Add $bin to your PATH to use dgrn." ;;
esac
say "Agents: dgrn --skill. People: dgrn --help."
