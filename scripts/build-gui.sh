#!/usr/bin/env bash
# Build the desktop GUI (`gui/`, FLTK) and package it as
# dist/cavesson-gui-<version>-<host-triple>.tar.gz
#
# Unlike `cavesson`/`cavesson-tui` (static musl), the GUI is a native X11
# application, so it is built for the host (glibc) and links X11/Pango/Cairo
# dynamically. Runtime packages (Debian/Ubuntu names):
#   libx11-6 libxinerama1 libxcursor1 libxfixes3
#   libpango-1.0-0 libpangocairo-1.0-0 libcairo2
# Build prerequisites:
#   sudo apt install cmake g++ make pkg-config \
#     libx11-dev libxft-dev libxinerama-dev libxcursor-dev libxfixes-dev \
#     libxext-dev libxrender-dev libfontconfig1-dev libfreetype-dev \
#     libpng-dev zlib1g-dev libpango1.0-dev libcairo2-dev libglib2.0-dev
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' gui/Cargo.toml | head -n1)"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
NAME="cavesson-gui-${VERSION}-${HOST}"
BIN="gui/target/release/cavesson-gui"

log() { printf '==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# Hash every release artifact present in dist/. RELEASE_NOTES-*.md lives in the
# repo root (dist/ is gitignored), so it may be absent in CI: only hash files
# that actually exist.
write_sha256sums() {
  local hasher="sha256sum"
  command -v "$hasher" >/dev/null 2>&1 || hasher="shasum -a 256"
  (
    cd dist || exit 1
    set --
    for f in RELEASE_NOTES-*.md *.tar.gz *.deb *.rpm *.zip; do
      if [ -f "$f" ]; then set -- "$@" "$f"; fi
    done
    if [ "$#" -gt 0 ]; then $hasher "$@" > SHA256SUMS; fi
  )
}

[ -n "$VERSION" ] || die "cannot read version from gui/Cargo.toml"

# cmake is required to build bundled FLTK; fall back to a local bootstrap.
if ! command -v cmake >/dev/null 2>&1; then
  for d in "${XDG_CACHE_HOME:-$HOME/.cache}"/tools/cmake-*/bin; do
    if [ -x "$d/cmake" ]; then
      export PATH="$d:$PATH"
      break
    fi
  done
fi
command -v cmake >/dev/null 2>&1 || die "cmake not found (see prerequisites in this script)"
command -v c++ >/dev/null 2>&1 || die "C++ compiler not found (see prerequisites in this script)"
command -v pkg-config >/dev/null 2>&1 || die "pkg-config not found (see prerequisites in this script)"
pkg-config --exists x11 xinerama xcursor xfixes pango cairo fontconfig freetype2 || \
  die "X11/Pango/Cairo dev files not found (see prerequisites in this script)"

log "building cavesson-gui $VERSION (release)"
cargo build --release --locked --manifest-path gui/Cargo.toml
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
Needs:    libx11-6, libxinerama1, libxcursor1, libxfixes3,
          libpango-1.0-0, libpangocairo-1.0-0, libcairo2
          (sudo apt install libx11-6 libxinerama1 libxcursor1 libxfixes3 libpango-1.0-0 libpangocairo-1.0-0 libcairo2)
Display:  X11 (native Xorg or XWayland). On Wayland sessions run with XWayland enabled.
Sessions are shared with 'cavesson chat' and 'cavesson-tui' (same .agent/state.db).
TXT
tar -C "$STAGE" -czf "dist/${NAME}.tar.gz" "$NAME"
rm -rf "$STAGE"

write_sha256sums
cat dist/SHA256SUMS
log "done: dist/${NAME}.tar.gz"
