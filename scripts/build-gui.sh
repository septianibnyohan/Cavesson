#!/usr/bin/env bash
# Build the desktop GUI (`gui/`, Tauri) and package it as
# dist/cavesson-gui-<version>-<host-triple>.tar.gz
#
# Unlike `cavesson`/`cavesson-tui` (static musl), the GUI links GTK/WebKitGTK
# dynamically, so it is built for the host (glibc) and needs these at runtime:
#   libwebkit2gtk-4.1  libgtk-3  libsoup-3.0     (Debian/Ubuntu names)
# Build prerequisites:
#   sudo apt install pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev librsvg2-dev
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' gui/Cargo.toml | head -n1)"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
NAME="cavesson-gui-${VERSION}-${HOST}"
BIN="gui/target/release/cavesson-gui"

log() { printf '==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ -n "$VERSION" ] || die "cannot read version from gui/Cargo.toml"
command -v pkg-config >/dev/null 2>&1 || die "pkg-config not found (see prerequisites in this script)"
pkg-config --exists webkit2gtk-4.1 || die "webkit2gtk-4.1 dev files not found (see prerequisites in this script)"

log "building cavesson-gui $VERSION (release)"
cargo build --release --manifest-path gui/Cargo.toml
[ -x "$BIN" ] || die "binary not found: $BIN"
strip "$BIN"
file "$BIN" || true

STAGE="dist/${NAME}"
log "packaging dist/${NAME}.tar.gz"
rm -rf "$STAGE"
mkdir -p "$STAGE/${NAME}"
cp "$BIN" "$STAGE/${NAME}/cavesson-gui"
cp gui/icons/icon.png "$STAGE/${NAME}/icon.png"
cat > "$STAGE/${NAME}/README.txt" <<TXT
cavesson-gui ${VERSION}

Run:      ./cavesson-gui [PATH] [--mode safe|trusted|yolo] [--session ID] [--continue]
Needs:    libwebkit2gtk-4.1, libgtk-3, libsoup-3.0
          (sudo apt install libwebkit2gtk-4.1-0 libgtk-3-0 libsoup-3.0-0)
Sessions are shared with 'cavesson chat' and 'cavesson-tui' (same .agent/state.db).
TXT
tar -C "$STAGE" -czf "dist/${NAME}.tar.gz" "$NAME"
rm -rf "$STAGE"

( cd dist && sha256sum RELEASE_NOTES-*.md *.tar.gz 2>/dev/null > SHA256SUMS && cat SHA256SUMS )
log "done: dist/${NAME}.tar.gz"
