#!/bin/sh
# Builds a release binary into ~/.local/bin (replacing any older one), then
# restarts the core the planned way so running terminals pick up the new build
# (never handing this shell's environment to a core it has to start).
set -eu
cd "$(dirname "$0")/.."
nice -n 10 cargo build --locked --release
# Where cargo put the build: CARGO_TARGET_DIR if the maintainer moved it off this disk (see AGENTS.md), else target/.
out="${CARGO_TARGET_DIR:-target}/release"
bin="${DGRN_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$bin"
if [ "$(uname -s)" = Darwin ]; then
  app="$out/Dogr Backend.app"
  rm -rf "$app"
  sh scripts/mac-bundle "$out/dogr-backend" "$app"
  bash scripts/mac-sign "$app"
  "$app/Contents/MacOS/dogr-backend" --dgrn-install-bundle "$app/Contents/MacOS/dogr-backend" "$bin/dogr-backend"
else
  install -m 755 "$out/dogr-backend" "$bin/dogr-backend.new"
  mv -f "$bin/dogr-backend.new" "$bin/dogr-backend"
fi
[ -e "$bin/dgrn" ] || [ -L "$bin/dgrn" ] || ln -s dogr-backend "$bin/dgrn"
sh scripts/restart-core.sh "$bin/dogr-backend"
