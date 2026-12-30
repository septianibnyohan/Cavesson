#!/usr/bin/env bash
# Build a fully static (musl) release of `cavesson` and `cavesson-tui` that runs on
# any Linux distribution/version with the same CPU architecture (no glibc dependency).
# The desktop GUI (`gui/`, FLTK/X11) links X11/Pango/Cairo dynamically, so it is packaged
# separately by scripts/build-gui.sh.
#
# Usage:
#   scripts/build-release.sh                                    # x86_64-unknown-linux-musl
#   TARGET=aarch64-unknown-linux-musl scripts/build-release.sh  # cross: needs a cross musl-gcc
#
# musl C compiler resolution order:
#   1. $MUSL_CC if set
#   2. `musl-gcc` on PATH (e.g. `sudo apt install musl-tools`)
#   3. bootstrap: extract the distro's musl-tools/musl-dev/musl .deb into
#      ${XDG_CACHE_HOME:-$HOME/.cache}/cavesson-musl-tools (no sudo required, x86_64 only)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TARGET="${TARGET:-x86_64-unknown-linux-musl}"
VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
NAME="cavesson-${VERSION}-${TARGET}"
BIN="target/${TARGET}/release/cavesson"
TUI_BIN="tui/target/${TARGET}/release/cavesson-tui"
CACHE="${XDG_CACHE_HOME:-$HOME/.cache}/cavesson-musl-tools"

log() { printf '==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ -n "$VERSION" ] || die "cannot read version from Cargo.toml"

TARGET_US="${TARGET//-/_}"
CC_VAR="CC_${TARGET_US}"
LINKER_VAR="CARGO_TARGET_${TARGET^^}_LINKER"
LINKER_VAR="${LINKER_VAR//-/_}"
HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"

# --- 1. Rust target ---------------------------------------------------------
if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed | grep -qx "$TARGET"; then
    log "installing rust target $TARGET"
    rustup target add "$TARGET"
  fi
fi

# --- 2. musl C toolchain (only for *-musl targets) --------------------------
bootstrap_musl_tools() {
  command -v apt-get >/dev/null 2>&1 || die "musl-gcc not found and apt-get unavailable; install musl-tools (sudo apt install musl-tools) and re-run"
  command -v dpkg-deb >/dev/null 2>&1 || die "dpkg-deb not found; install musl-tools manually"
  [ "$TARGET" = "x86_64-unknown-linux-musl" ] || die "bootstrap only supports x86_64; install a cross musl-gcc and set MUSL_CC"
  local arch="${TARGET%%-*}" # x86_64
  log "musl-gcc not found; bootstrapping musl-tools into $CACHE (no sudo)"
  mkdir -p "$CACHE/debs" "$CACHE/root" "$CACHE/bin"
  if ! ls "$CACHE"/debs/*.deb >/dev/null 2>&1; then
    ( cd "$CACHE/debs" && apt-get download musl-tools musl-dev musl ) >/dev/null
  fi
  for deb in "$CACHE"/debs/*.deb; do dpkg-deb -x "$deb" "$CACHE/root"; done
  local p="$CACHE/root"
  # The distro specs file hardcodes /usr paths; rewrite them to the private prefix.
  sed -e "s#/usr/lib/${arch}-linux-musl#$p/usr/lib/${arch}-linux-musl#g" \
      -e "s#/usr/include/${arch}-linux-musl#$p/usr/include/${arch}-linux-musl#g" \
      "$p/usr/lib/${arch}-linux-musl/musl-gcc.specs" > "$CACHE/musl-gcc.specs"
  cat > "$CACHE/bin/musl-gcc" <<EOF
#!/bin/sh
exec gcc "\$@" -specs "$CACHE/musl-gcc.specs"
EOF
  chmod +x "$CACHE/bin/musl-gcc"
  C_RESOLVED="$CACHE/bin/musl-gcc"
}

if [[ "$TARGET" == *-musl ]]; then
  if [ -n "${MUSL_CC:-}" ]; then
    C_RESOLVED="$MUSL_CC"
  elif command -v musl-gcc >/dev/null 2>&1; then
    C_RESOLVED="$(command -v musl-gcc)"
  else
    bootstrap_musl_tools
  fi
  log "musl C compiler: $C_RESOLVED"
  export "$CC_VAR=$C_RESOLVED"
  export "$LINKER_VAR=$C_RESOLVED"
fi

# --- 3. Build ---------------------------------------------------------------
log "building $TARGET (release)"
cargo build --release --target "$TARGET"
[ -x "$BIN" ] || die "binary not found: $BIN"
log "building cavesson-tui $TARGET (release)"
cargo build --release --target "$TARGET" --manifest-path tui/Cargo.toml
[ -x "$TUI_BIN" ] || die "binary not found: $TUI_BIN"

# --- 4. Strip + verify static ----------------------------------------------
STRIP="${STRIP_CMD:-strip}"
if [ "${TARGET%%-*}" != "${HOST_TRIPLE%%-*}" ] && [ -z "${STRIP_CMD:-}" ]; then
  if command -v llvm-strip >/dev/null 2>&1; then
    STRIP="llvm-strip"
  else
    die "cross-arch target $TARGET needs llvm-strip to strip the binary (or set STRIP_CMD)"
  fi
fi
log "stripping with $STRIP"
"$STRIP" "$BIN" "$TUI_BIN"

if [[ "$TARGET" == *-musl ]] && command -v ldd >/dev/null 2>&1; then
  for b in "$BIN" "$TUI_BIN"; do
    if ! ldd "$b" 2>&1 | grep -qiE 'not a dynamic executable|statically linked'; then
      ldd "$b" >&2 || true
      die "$b is not statically linked"
    fi
  done
fi
file "$BIN" "$TUI_BIN" || true

log "smoke test"
"$BIN" --version
"$TUI_BIN" --version

# --- 5. Package -------------------------------------------------------------
STAGE="dist/${NAME}"
log "packaging dist/${NAME}.tar.gz"
rm -rf "$STAGE"
mkdir -p "$STAGE/${NAME}/docs" "$STAGE/${NAME}/assets"
cp "$BIN" "$STAGE/${NAME}/cavesson"
cp "$TUI_BIN" "$STAGE/${NAME}/cavesson-tui"
cp README.md "$STAGE/${NAME}/README.md"
cp docs/product.md docs/plan-interactive-loop.md docs/rust_ai_agent_harness_cli_v1_2_web_mockup.html "$STAGE/${NAME}/docs/"
cp assets/* "$STAGE/${NAME}/assets/"
[ -f "dist/RELEASE_NOTES-${VERSION}.md" ] && cp "dist/RELEASE_NOTES-${VERSION}.md" "$STAGE/${NAME}/"
tar -C "$STAGE" -czf "dist/${NAME}.tar.gz" "$NAME"
rm -rf "$STAGE"

# --- 6. Checksums -----------------------------------------------------------
( cd dist && sha256sum RELEASE_NOTES-*.md *.tar.gz 2>/dev/null > SHA256SUMS && cat SHA256SUMS )

log "done: dist/${NAME}.tar.gz"
