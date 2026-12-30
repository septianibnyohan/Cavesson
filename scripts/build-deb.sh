#!/usr/bin/env bash
# Build a Debian package (.deb) of cavesson for the host architecture, bundling:
#   /usr/bin/cavesson       (static musl CLI)
#   /usr/bin/cavesson-tui   (static musl TUI)
#   /usr/bin/cavesson-gui   (FLTK desktop GUI, links X11/Pango/Cairo dynamically)
#   desktop entry, icon, docs
#
# The binaries are produced by scripts/build-release.sh (musl) and
# scripts/build-gui.sh (glibc); this script rebuilds them first if missing or stale.
#
# Usage:
#   scripts/build-deb.sh            # build binaries if stale, then package
#   scripts/build-deb.sh --no-build # package existing binaries as-is
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

NO_BUILD=0
[ "${1:-}" = "--no-build" ] && NO_BUILD=1

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
# Default to the static musl build of the host architecture.
case "${HOST%%-*}" in
  aarch64) DEFAULT_TARGET="aarch64-unknown-linux-musl" ;;
  *) DEFAULT_TARGET="x86_64-unknown-linux-musl" ;;
esac
TARGET="${TARGET:-$DEFAULT_TARGET}"
BIN="target/${TARGET}/release/cavesson"
TUI_BIN="tui/target/${TARGET}/release/cavesson-tui"
GUI_BIN="gui/target/release/cavesson-gui"

case "${HOST%%-*}" in
  x86_64) DEB_ARCH="amd64" ;;
  aarch64) DEB_ARCH="arm64" ;;
  *) DEB_ARCH="${HOST%%-*}" ;;
esac

PKG="cavesson"
OUT="dist/${PKG}_${VERSION}_${DEB_ARCH}.deb"
STAGE="dist/_deb/${PKG}_${VERSION}_${DEB_ARCH}"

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

[ -n "$VERSION" ] || die "cannot read version from Cargo.toml"
command -v dpkg-deb >/dev/null 2>&1 || die "dpkg-deb not found"

# --- 1. Build binaries if missing or stale ----------------------------------
stale() {
  [ -x "$1" ] || return 0
  [ -n "$(find src tui/src tui/Cargo.toml Cargo.toml -newer "$1" -type f 2>/dev/null | head -n1)" ] && return 0
  return 1
}
stale_gui() {
  [ -x "$GUI_BIN" ] || return 0
  [ -n "$(find gui/src gui/Cargo.toml -newer "$GUI_BIN" -type f 2>/dev/null | head -n1)" ] && return 0
  return 1
}

if [ "$NO_BUILD" -eq 0 ]; then
  if stale "$BIN" || stale "$TUI_BIN"; then
    log "CLI/TUI binaries missing or stale; running scripts/build-release.sh"
    TARGET="$TARGET" scripts/build-release.sh
  fi
  if stale_gui; then
    log "GUI binary missing or stale; running scripts/build-gui.sh"
    scripts/build-gui.sh
  fi
fi
for b in "$BIN" "$TUI_BIN" "$GUI_BIN"; do
  [ -x "$b" ] || die "binary not found: $b (re-run without --no-build)"
done

# --- 2. Stage filesystem tree ----------------------------------------------
log "staging $STAGE"
rm -rf "$STAGE"
mkdir -p "$STAGE/DEBIAN" \
         "$STAGE/usr/bin" \
         "$STAGE/usr/share/applications" \
         "$STAGE/usr/share/icons/hicolor/128x128/apps" \
         "$STAGE/usr/share/doc/${PKG}"

install -m 0755 "$BIN"     "$STAGE/usr/bin/cavesson"
install -m 0755 "$TUI_BIN" "$STAGE/usr/bin/cavesson-tui"
install -m 0755 "$GUI_BIN" "$STAGE/usr/bin/cavesson-gui"
install -m 0644 gui/icons/128x128.png "$STAGE/usr/share/icons/hicolor/128x128/apps/cavesson.png"
install -m 0644 README.md "$STAGE/usr/share/doc/${PKG}/README.md"
for notes in "RELEASE_NOTES-${VERSION}.md" "dist/RELEASE_NOTES-${VERSION}.md"; do
  if [ -f "$notes" ]; then
    install -m 0644 "$notes" "$STAGE/usr/share/doc/${PKG}/RELEASE_NOTES.md"
    break
  fi
done
cat > "$STAGE/usr/share/doc/${PKG}/copyright" <<TXT
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: cavesson
Upstream-Contact: Cavesson contributors
Source: https://github.com/cavesson/cavesson

Files: *
Copyright: Cavesson contributors
License: MIT
 Permission is hereby granted, free of charge, to any person obtaining a copy
 of this software and associated documentation files (the "Software"), to deal
 in the Software without restriction, including without limitation the rights
 to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 copies of the Software, and to permit persons to whom the Software is
 furnished to do so, subject to the following conditions:

 The above copyright notice and this permission notice shall be included in all
 copies or substantial portions of the Software.

 THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 SOFTWARE.
TXT

cat > "$STAGE/usr/share/applications/cavesson.desktop" <<'TXT'
[Desktop Entry]
Type=Application
Name=Cavesson
Comment=AI coding agent harness
Exec=cavesson-gui %U
Icon=cavesson
Terminal=false
Categories=Development;IDE;
Keywords=ai;agent;chat;coding;
StartupWMClass=dev.cavesson.gui
TXT
chmod 0644 "$STAGE/usr/share/applications/cavesson.desktop"

# --- 3. DEBIAN control files ------------------------------------------------
SIZE_KB="$(du -sk "$STAGE/usr" | cut -f1)"
cat > "$STAGE/DEBIAN/control" <<TXT
Package: ${PKG}
Version: ${VERSION}
Section: devel
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${SIZE_KB}
Depends: libx11-6, libglib2.0-0, libxinerama1, libxcursor1, libxfixes3, libpango-1.0-0, libpangocairo-1.0-0, libcairo2
Maintainer: Cavesson contributors <noreply@cavesson.dev>
Description: deterministic, crash-recoverable AI coding agent harness
 Cavesson is a secure, crash-recoverable AI coding agent harness.
 It ships three front-ends sharing one engine (sessions, slash commands,
 approvals, SQLite state):
   * cavesson      - CLI / REPL (static musl binary, no runtime deps)
   * cavesson-tui  - full-screen terminal UI (static musl binary)
   * cavesson-gui  - FLTK (X11) desktop GUI
 .
 The GUI links glibc dynamically and needs glibc >= 2.39
 (Ubuntu 24.04+, Debian 13+); the CLI and TUI are fully static.
TXT

cat > "$STAGE/DEBIAN/postinst" <<'TXT'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
  command -v gtk-update-icon-cache >/dev/null 2>&1 && \
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
  command -v update-desktop-database >/dev/null 2>&1 && \
    update-desktop-database -q /usr/share/applications 2>/dev/null || true
fi
exit 0
TXT
chmod 0755 "$STAGE/DEBIAN/postinst"

cat > "$STAGE/DEBIAN/postrm" <<'TXT'
#!/bin/sh
set -e
if [ "$1" = "remove" ] || [ "$1" = "purge" ]; then
  command -v gtk-update-icon-cache >/dev/null 2>&1 && \
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
  command -v update-desktop-database >/dev/null 2>&1 && \
    update-desktop-database -q /usr/share/applications 2>/dev/null || true
fi
exit 0
TXT
chmod 0755 "$STAGE/DEBIAN/postrm"

# --- 4. Build the .deb ------------------------------------------------------
log "building $OUT"
dpkg-deb --root-owner-group --build "$STAGE" "$OUT" >/dev/null
rm -rf "dist/_deb"

# --- 5. Verify + checksums --------------------------------------------------
dpkg-deb --info "$OUT" | sed -n '1,25p'
dpkg-deb --contents "$OUT" | sed 's/^/    /'
write_sha256sums
grep -- '.deb$' dist/SHA256SUMS

log "done: $OUT"
