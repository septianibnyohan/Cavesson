#!/usr/bin/env bash
# Cross-build the Windows release from Linux (no Windows machine, no sudo).
#
# Toolchain: cargo-zigbuild + zig (downloaded into ~/.cache/cavesson-tools when
# missing) targeting x86_64-pc-windows-gnu. The GUI links FLTK's prebuilt
# libraries (`--features bundled`), so no Visual Studio / vcpkg is needed.
#
# Usage:
#   scripts/build-windows-cross.sh            # build + package
#   scripts/build-windows-cross.sh --no-build # package existing binaries
#
# Env:
#   TARGET=x86_64-pc-windows-gnu   cargo target
#   ZIG_BIN=/path/to/zig           use this zig instead of downloading one
#   ZIG_VERSION=0.17.1             zig release to fetch
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

NO_BUILD=0
if [ "${1:-}" = "--no-build" ]; then NO_BUILD=1; fi

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
TARGET="${TARGET:-x86_64-pc-windows-gnu}"
ZIG_VERSION="${ZIG_VERSION:-0.17.1}"
TOOLS="${XDG_CACHE_HOME:-$HOME/.cache}/cavesson-tools"

BIN="target/${TARGET}/release/cavesson.exe"
TUI_BIN="tui/target/${TARGET}/release/cavesson-tui.exe"
GUI_BIN="gui/target/${TARGET}/release/cavesson-gui.exe"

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
case "$TARGET" in
  *-windows-*) ;;
  *) die "TARGET must be a Windows target, got: $TARGET" ;;
esac
[ "$(uname -s)" != "MINGW64_NT-10.0" ] || die "run this on Linux/macOS; on Windows use scripts/package-windows.ps1"

# --- 1. zig (no sudo: extracted into the cache dir) --------------------------
resolve_zig() {
  if [ -n "${ZIG_BIN:-}" ] && [ -x "${ZIG_BIN}" ]; then printf '%s\n' "${ZIG_BIN}"; return; fi
  if command -v zig >/dev/null 2>&1; then command -v zig; return; fi
  local cached="$TOOLS/zig/zig"
  if [ -x "$cached" ]; then printf '%s\n' "$cached"; return; fi
  [ "$(uname -s)/$(uname -m)" = "Linux/x86_64" ] || die "no zig found and no prebuilt download for $(uname -s)/$(uname -m); set ZIG_BIN"
  local url="https://ziglang.org/download/${ZIG_VERSION}/zig-x86_64-linux-${ZIG_VERSION}.tar.xz"
  local sum=""
  case "$ZIG_VERSION" in
    0.17.1) sum="3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a" ;;
  esac
  printf '==> downloading zig %s into %s\n' "$ZIG_VERSION" "$TOOLS" >&2
  mkdir -p "$TOOLS"
  curl -sSL -o "$TOOLS/zig.tar.xz" "$url"
  if [ -n "$sum" ]; then
    echo "${sum}  $TOOLS/zig.tar.xz" | sha256sum -c - >&2
  fi
  tar -xJf "$TOOLS/zig.tar.xz" -C "$TOOLS"
  rm -f "$TOOLS/zig.tar.xz"
  mv -f "$TOOLS/zig-x86_64-linux-${ZIG_VERSION}" "$TOOLS/zig"
  printf '%s\n' "$cached"
}

# --- 2. Build ---------------------------------------------------------------
if [ "$NO_BUILD" -eq 0 ]; then
  ZIG="$(resolve_zig)"
  log "zig: $ZIG ($("$ZIG" version))"
  export PATH="$(dirname "$ZIG"):$PATH"

  if ! command -v cargo-zigbuild >/dev/null 2>&1; then
    log "installing cargo-zigbuild (cargo install cargo-zigbuild --locked)"
    cargo install cargo-zigbuild --locked
  fi
  if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx "$TARGET"; then
    log "installing rust target $TARGET"
    rustup target add "$TARGET"
  fi

  log "building cavesson (CLI) for $TARGET (release)"
  cargo zigbuild --release --locked --target "$TARGET"
  log "building cavesson-tui for $TARGET (release)"
  cargo zigbuild --release --locked --target "$TARGET" --manifest-path tui/Cargo.toml
  log "building cavesson-gui for $TARGET (release, FLTK bundled)"
  cargo zigbuild --release --locked --target "$TARGET" --manifest-path gui/Cargo.toml --features bundled
fi

# --- 3. Verify the PE binaries ----------------------------------------------
for b in "$BIN" "$TUI_BIN" "$GUI_BIN"; do
  [ -f "$b" ] || die "binary not found: $b (re-run without --no-build)"
done
file "$BIN" "$TUI_BIN" "$GUI_BIN"
if command -v objdump >/dev/null 2>&1; then
  for b in "$BIN" "$TUI_BIN" "$GUI_BIN"; do
    if objdump -p "$b" | grep -i 'DLL Name' | grep -qiE 'libgcc|winpthread|libstdc\+\+'; then
      die "$b imports a non-system runtime DLL; it would not run on a clean Windows install"
    fi
  done
fi

# --- 4. Package -------------------------------------------------------------
ARCH="${TARGET%%-*}"
NAME="cavesson-${VERSION}-windows-${ARCH}"
STAGE="dist/${NAME}"
log "staging dist/${NAME}"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp "$BIN"     "$STAGE/cavesson.exe"
cp "$TUI_BIN" "$STAGE/cavesson-tui.exe"
cp "$GUI_BIN" "$STAGE/cavesson-gui.exe"
cp gui/icons/icon.ico "$STAGE/cavesson.ico"
cp README.md "$STAGE/README.md"
cat > "$STAGE/README.txt" <<TXT
cavesson ${VERSION} for Windows (${ARCH})

  cavesson.exe      CLI / REPL  (cavesson.exe chat | run | sessions | config ...)
  cavesson-tui.exe  full-screen terminal UI (runs as: cavesson.exe tui)
  cavesson-gui.exe  desktop GUI (double-click it, or: cavesson-gui.exe [PATH])

Add this folder to PATH to run cavesson from any directory. All three front-ends
share one engine and the same sessions (.agent\state.db).

Notes:
  * run_command executes through PowerShell.
  * A cancelled command is killed with Child::kill; Windows Job Objects (killing
    the whole process tree) are not implemented yet. WSL2 is recommended for
    shell-heavy or sandbox-sensitive work.
TXT

log "packaging dist/${NAME}.zip"
rm -f "dist/${NAME}.zip"
( cd dist && zip -qr -X "${NAME}.zip" "$NAME" )
rm -rf "$STAGE"

# --- 5. Checksums -----------------------------------------------------------
write_sha256sums
grep -- "${NAME}.zip" dist/SHA256SUMS

log "done: dist/${NAME}.zip"
