#!/usr/bin/env bash
# Build an RPM package (.rpm) of cavesson for the host architecture, bundling:
#   /usr/bin/cavesson       (static musl CLI)
#   /usr/bin/cavesson-tui   (static musl TUI)
#   /usr/bin/cavesson-gui   (FLTK desktop GUI, links X11/Pango/Cairo dynamically)
#   desktop entry, icon, docs
#
# Works on Fedora/RHEL (sudo dnf install rpm-build) and on Debian/Ubuntu
# (sudo apt install rpm); no COPR account or network access is needed.
#
# Usage:
#   scripts/build-rpm.sh              # build binaries if stale, then package
#   scripts/build-rpm.sh --no-build   # package existing binaries as-is
#
# Env:
#   TARGET=...            CLI/TUI cargo target (default: the host musl triple)
#   FLTK_BUNDLED=1        build the GUI with FLTK's prebuilt libraries
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

NO_BUILD=0
if [ "${1:-}" = "--no-build" ]; then NO_BUILD=1; fi

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
HOST="$(rustc -vV | sed -n 's/^host: //p')"
case "${HOST%%-*}" in
  x86_64) DEFAULT_TARGET="x86_64-unknown-linux-musl"; RPM_ARCH="x86_64" ;;
  aarch64) DEFAULT_TARGET="aarch64-unknown-linux-musl"; RPM_ARCH="aarch64" ;;
  *) DEFAULT_TARGET="$HOST"; RPM_ARCH="${HOST%%-*}" ;;
esac
TARGET="${TARGET:-$DEFAULT_TARGET}"
BIN="target/${TARGET}/release/cavesson"
TUI_BIN="tui/target/${TARGET}/release/cavesson-tui"
GUI_BIN="gui/target/release/cavesson-gui"

PKG="cavesson"
OUT="dist/${PKG}-${VERSION}-1.${RPM_ARCH}.rpm"
# rpmbuild runs %install from its own build directory, so every source path in
# the spec below is absolute.
RPMTOP="${ROOT}/dist/_rpm"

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
command -v rpmbuild >/dev/null 2>&1 || die \
  "rpmbuild not found (Fedora: sudo dnf install rpm-build; Debian/Ubuntu: sudo apt install rpm)"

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
    if [ "${FLTK_BUNDLED:-0}" = "1" ]; then
      log "GUI binary missing or stale; building with FLTK's bundled libraries"
      cargo build --release --manifest-path gui/Cargo.toml --features bundled
    else
      log "GUI binary missing or stale; running scripts/build-gui.sh"
      scripts/build-gui.sh
    fi
  fi
fi
[ -x "$BIN" ] || die "binary not found: $BIN (re-run without --no-build)"
[ -x "$TUI_BIN" ] || die "binary not found: $TUI_BIN (re-run without --no-build)"
HAVE_GUI=0
if [ -x "$GUI_BIN" ]; then HAVE_GUI=1; fi

# --- 2. Desktop entry + spec file -------------------------------------------
rm -rf "$RPMTOP"
mkdir -p "$RPMTOP"/BUILD "$RPMTOP"/RPMS "$RPMTOP"/SOURCES "$RPMTOP"/SPECS "$RPMTOP"/SRPMS
DESKTOP="$RPMTOP/SOURCES/cavesson.desktop"
cat > "$DESKTOP" <<'TXT'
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

REQUIRES_LINE=""
INSTALL_GUI=":"
FILES_GUI=""
if [ "$HAVE_GUI" -eq 1 ]; then
  # Fedora/RHEL package names; the GUI links these dynamically (see objdump -p).
  REQUIRES_LINE="Requires:       libX11, libXinerama, libXcursor, libXfixes, pango, cairo, glib2"
  INSTALL_GUI="install -D -m 0755 ${ROOT}/${GUI_BIN} %{buildroot}%{_bindir}/cavesson-gui
install -D -m 0644 ${ROOT}/gui/icons/128x128.png %{buildroot}%{_datadir}/icons/hicolor/128x128/apps/cavesson.png
install -D -m 0644 ${DESKTOP} %{buildroot}%{_datadir}/applications/cavesson.desktop"
  FILES_GUI="%{_bindir}/cavesson-gui
%{_datadir}/icons/hicolor/128x128/apps/cavesson.png
%{_datadir}/applications/cavesson.desktop"
fi

SPEC="$RPMTOP/SPECS/${PKG}.spec"
cat > "$SPEC" <<SPEC_EOF
%global debug_package %{nil}
%global __os_install_post %{nil}

Name:           ${PKG}
Version:        ${VERSION}
Release:        1
Summary:        Deterministic, crash-recoverable AI coding agent harness
License:        MIT
URL:            https://github.com/cavesson/cavesson
BuildArch:      ${RPM_ARCH}
${REQUIRES_LINE}

%description
Cavesson is a secure, crash-recoverable AI coding agent harness. It ships three
front-ends sharing one engine (sessions, slash commands, approvals, SQLite state):
  * cavesson      - CLI / REPL (static musl binary, no runtime deps)
  * cavesson-tui  - full-screen terminal UI (static musl binary)
  * cavesson-gui  - FLTK desktop GUI, needs X11 + Pango/Cairo at runtime

%install
install -D -m 0755 ${ROOT}/${BIN} %{buildroot}%{_bindir}/cavesson
install -D -m 0755 ${ROOT}/${TUI_BIN} %{buildroot}%{_bindir}/cavesson-tui
install -D -m 0644 ${ROOT}/README.md %{buildroot}%{_datadir}/doc/cavesson/README.md
${INSTALL_GUI}

%files
%{_bindir}/cavesson
%{_bindir}/cavesson-tui
%dir %{_datadir}/doc/cavesson
%{_datadir}/doc/cavesson/README.md
${FILES_GUI}

%changelog
* $(LC_ALL=C date '+%a %b %d %Y') Cavesson contributors - ${VERSION}-1
- Release ${VERSION}
SPEC_EOF

# --- 3. Build the .rpm ------------------------------------------------------
log "building $OUT"
LOG="$RPMTOP/rpmbuild.log"
if ! rpmbuild --define "_topdir ${RPMTOP}" -bb "$SPEC" > "$LOG" 2>&1; then
  tail -n 40 "$LOG" >&2
  die "rpmbuild failed (full log: ${LOG})"
fi
BUILT="$(find "$RPMTOP/RPMS" -name '*.rpm' -type f | head -n1)"
[ -n "$BUILT" ] || die "rpmbuild produced no .rpm"
cp "$BUILT" "$OUT"
rm -rf "$RPMTOP"

# --- 4. Verify + checksums --------------------------------------------------
rpm -qp --queryformat '%{NAME} %{VERSION}-%{RELEASE}.%{ARCH}\n' "$OUT" 2>/dev/null || true
rpm -qpl "$OUT" 2>/dev/null | sed 's/^/    /' || true
write_sha256sums
grep -- '\.rpm$' dist/SHA256SUMS

log "done: $OUT"
