#!/usr/bin/env python3
"""Turn a pristine upstream herdr-core tree into dogr-backend (command `dgrn`).

Run it from the repository root on a tree that came straight from upstream
(`herdrdev/herdr-core`), never on master: master already holds hand-written
mentions of the upstream names ("upstream `herdr-core` / `hc`") that these
rules would rewrite. The upstream sync recipe is in docs/dogr-backend/rollout.md.

    python3 scripts/rebrand.py
    git format-patch --stdout <range> | python3 scripts/rebrand.py --filter | git am

The second form rewrites a patch made on a pristine upstream branch so it applies
here; lines that rustfmt or a hand edit changed may still need fixing by hand.

It does two mechanical things: move three paths, then rewrite names inside
tracked text files. Everything that is a decision rather than a rename (no
default release service, identifier-only macOS signature, the coexistence
test) lives in normal commits on master, not here.

After it, the longer names change rustfmt's line wrapping and the generated
files, so also run `just fmt`, regenerate the schema and the command docs
(`DGRN_UPDATE_SCHEMA=1 cargo test -p dogr-backend --test m0`, then
`sh scripts/docs.sh --write`), and let cargo refresh Cargo.lock.
"""
import pathlib
import re
import subprocess
import sys

# Paths that carry the old name. Order does not matter; a missing source is skipped.
MOVES = [
    ("crates/herdr-core", "crates/dogr-backend"),
    ("skills/herdr-core", "skills/dogr-backend"),
    ("schema/hc.openrpc.json", "schema/dgrn.openrpc.json"),
]

# History and frozen artifacts keep the names they were written with.
SKIP_FILES = {"CHANGELOG.md", "schema/released.openrpc.json"}
SKIP_PREFIXES = ("vendor/",)

# Strings that must survive the rules: the upstream repository link, the wire
# ALPN (changing it would cut this fork off from upstream peers on the network
# transport), and the desktop client capability name `dogr-hc`.
KEEP = ["herdrdev/herdr-core", "herdr-core/1", "dogr-hc"]

# Applied in order. `hc` and `HC_` only match as whole words, so `ssh`, `echo`
# and `a_hc_b` stay untouched.
RULES = [
    (r"herdr_core", "dogr_backend"),
    (r"herdr-core", "dogr-backend"),
    (r"Herdr Core", "Dogr Backend"),
    (r"dev\.herdr\.core", "dev.dogr.backend"),
    (r"HERDR_RELEASES_URL", "DGRN_RELEASES_URL"),
    (r"(?<![A-Za-z0-9])HC_", "DGRN_"),
    (r"(?<![A-Za-z0-9])hc(?![A-Za-z0-9])", "dgrn"),
    # `hc` right after a Rust string escape, as in "\nhc ls", has no word boundary before it.
    (r"(?<=\\n)hc(?![A-Za-z0-9])", "dgrn"),
    (r"\bWINDOWS_HC\b", "WINDOWS_DGRN"),
    # "an hc" became "an dgrn"; "dgrn" starts with a consonant sound.
    (r"\b([Aa])n dgrn\b", r"\1 dgrn"),
]


def rebrand_text(text: str) -> str:
    """Apply KEEP and RULES to one file's text and return the new text (pure, no IO)."""
    # Park the protected strings behind NUL-delimited placeholders so no rule can see them.
    for i, keep in enumerate(KEEP):
        text = text.replace(keep, f"\x00KEEP{i}\x00")
    for pattern, replacement in RULES:
        text = re.sub(pattern, replacement, text)
    for i, keep in enumerate(KEEP):
        text = text.replace(f"\x00KEEP{i}\x00", keep)
    return text


def git(*args: str) -> str:
    """Run a git command in the current directory and return its stdout."""
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout


def main() -> int:
    if sys.argv[1:] == ["--filter"]:
        # Patch mode: paths in the diff headers are plain text, so the same rules rename them too.
        sys.stdout.write(rebrand_text(sys.stdin.read()))
        return 0
    if not pathlib.Path(".git").exists():
        print("run this from the repository root", file=sys.stderr)
        return 1
    for old, new in MOVES:
        if pathlib.Path(old).exists() and not pathlib.Path(new).exists():
            git("mv", old, new)
    changed = 0
    for name in git("ls-files").splitlines():
        if name in SKIP_FILES or name.startswith(SKIP_PREFIXES):
            continue
        path = pathlib.Path(name)
        if not path.is_file() or path.is_symlink():
            continue
        try:
            old = path.read_text()
        except UnicodeDecodeError:
            continue  # binary file
        new = rebrand_text(old)
        if new != old:
            path.write_text(new)
            changed += 1
    print(f"rebranded {changed} files")
    return 0


if __name__ == "__main__":
    sys.exit(main())
