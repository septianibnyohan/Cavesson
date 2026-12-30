#!/usr/bin/env bash
# Build the macOS release: Cavesson.app (FLTK GUI linked against FLTK's prebuilt
# libraries) plus the self-contained CLI/TUI binaries, packaged as
#   dist/cavesson-<version>-macos-<x86_64|aarch64|universal>.tar.gz
#
# Usage:
#   scripts/bundle-macos.sh                    # host arch, build + bundle
#   MACOS_UNIVERSAL=1 scripts/bundle-macos.sh  # x86_64 + arm64 merged with lipo
#   scripts/bundle-macos.sh --no-build         # bundle existing binaries
#
# Optional signing and notarization (skipped when the variables are unset):
#   MACOS_SIGN_IDENTITY="Developer ID Application: Name (TEAMID)"
#   APPLE_ID=you@example.com APPLE_TEAM_ID=TEAMID APPLE_APP_PASSWORD=app-password
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

NO_BUILD=0
if [ "${1:-}" = "--no-build" ]; then NO_BUILD=1; fi

VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"

log() { printf '==> %s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

# Hash every release artifact present in dist/. RELEASE_NOTES-*.md lives in the
# repo root (dist/ is gitignored), so it may be absent in CI: only hash files
# that actually exist.  (bash 3.2 on macOS: avoid arrays)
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

[ "$(uname -s)" = "Darwin" ] || die "run this on macOS: it needs iconutil, lipo, codesign and ditto"
[ -n "$VERSION" ] || die "cannot read version from Cargo.toml"

case "$(uname -m)" in
  arm64|aarch64) HOST_TARGET="aarch64-apple-darwin" ;;
  x86_64) HOST_TARGET="x86_64-apple-darwin" ;;
  *) die "unsupported host arch: $(uname -m)" ;;
esac

if [ "${MACOS_UNIVERSAL:-0}" = "1" ]; then
  TARGETS=("x86_64-apple-darwin" "aarch64-apple-darwin")
  LABEL="universal"
else
  TARGETS=("$HOST_TARGET")
  LABEL="${HOST_TARGET%%-*}"
fi

# --- 1. Build ---------------------------------------------------------------
build_target() { # $1 = target triple
  local t="$1"
  if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx "$t"; then
    log "installing rust target $t"
    rustup target add "$t"
  fi
  log "building CLI/TUI for $t (release)"
  cargo build --release --locked --target "$t"
  cargo build --release --locked --target "$t" --manifest-path tui/Cargo.toml
  log "building cavesson-gui for $t (release, FLTK bundled)"
  cargo build --release --locked --target "$t" --manifest-path gui/Cargo.toml --features bundled
}

if [ "$NO_BUILD" -eq 0 ]; then
  for t in "${TARGETS[@]}"; do build_target "$t"; done
fi

CLI_SRC=()
TUI_SRC=()
GUI_SRC=()
for t in "${TARGETS[@]}"; do
  CLI_SRC+=("target/${t}/release/cavesson")
  TUI_SRC+=("tui/target/${t}/release/cavesson-tui")
  GUI_SRC+=("gui/target/${t}/release/cavesson-gui")
done
for f in "${CLI_SRC[@]}" "${TUI_SRC[@]}" "${GUI_SRC[@]}"; do
  [ -f "$f" ] || die "binary not found: $f (re-run without --no-build)"
done

# --- 2. Stage ---------------------------------------------------------------
NAME="cavesson-${VERSION}-macos-${LABEL}"
STAGE="dist/${NAME}"
APP="${STAGE}/${NAME}/Cavesson.app"
log "staging dist/${NAME}"
rm -rf "$STAGE"
mkdir -p "$STAGE/${NAME}" "${APP}/Contents/MacOS" "${APP}/Contents/Resources"

# Merge the per-arch binaries into one Mach-O (plain copy for single-arch builds).
combine() { # $1 = destination, $2.. = inputs
  local out="$1"
  shift
  if [ "$#" -eq 1 ]; then
    cp "$1" "$out"
  else
    lipo -create -output "$out" "$@"
  fi
  chmod 0755 "$out"
}

combine "$STAGE/${NAME}/cavesson" "${CLI_SRC[@]}"
combine "$STAGE/${NAME}/cavesson-tui" "${TUI_SRC[@]}"
combine "${APP}/Contents/MacOS/cavesson-gui" "${GUI_SRC[@]}"

# --- 3. App bundle ----------------------------------------------------------
cat > "${APP}/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Cavesson</string>
  <key>CFBundleDisplayName</key><string>Cavesson</string>
  <key>CFBundleIdentifier</key><string>dev.cavesson.gui</string>
  <key>CFBundleExecutable</key><string>cavesson-gui</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST

ICONSET="$STAGE/AppIcon.iconset"
mkdir -p "$ICONSET"
cp assets/icon-16.png   "$ICONSET/icon_16x16.png"
cp assets/icon-32.png   "$ICONSET/icon_16x16@2x.png"
cp assets/icon-32.png   "$ICONSET/icon_32x32.png"
cp assets/icon-64.png   "$ICONSET/icon_32x32@2x.png"
cp assets/icon-128.png  "$ICONSET/icon_128x128.png"
cp assets/icon-256.png  "$ICONSET/icon_128x128@2x.png"
cp assets/icon-256.png  "$ICONSET/icon_256x256.png"
cp assets/icon-512.png  "$ICONSET/icon_256x256@2x.png"
cp assets/icon-512.png  "$ICONSET/icon_512x512.png"
cp assets/icon-1024.png "$ICONSET/icon_512x512@2x.png"
iconutil -c icns "$ICONSET" -o "${APP}/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET"

# --- 4. Sign + notarize (optional) ------------------------------------------
SIGNED=0
if [ -n "${MACOS_SIGN_IDENTITY:-}" ]; then
  log "codesigning with ${MACOS_SIGN_IDENTITY}"
  SIGN_ARGS=(--force --options runtime --timestamp --sign "$MACOS_SIGN_IDENTITY")
  codesign "${SIGN_ARGS[@]}" "$STAGE/${NAME}/cavesson" "$STAGE/${NAME}/cavesson-tui"
  codesign "${SIGN_ARGS[@]}" "${APP}/Contents/MacOS/cavesson-gui"
  codesign "${SIGN_ARGS[@]}" "$APP"
  codesign --verify --deep --strict --verbose=2 "$APP"
  SIGNED=1
else
  log "MACOS_SIGN_IDENTITY not set: skipping codesign"
fi

if [ "$SIGNED" -eq 1 ] && [ -n "${APPLE_ID:-}" ] && [ -n "${APPLE_TEAM_ID:-}" ] \
  && [ -n "${APPLE_APP_PASSWORD:-}" ]; then
  log "notarizing with notarytool (can take a few minutes)"
  NZIP="$STAGE/Cavesson.zip"
  ditto -c -k --keepParent "$APP" "$NZIP"
  xcrun notarytool submit "$NZIP" \
    --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD" --wait
  xcrun stapler staple "$APP"
  rm -f "$NZIP"
else
  log "notarization credentials not set: skipping notarization"
fi

# --- 5. Package -------------------------------------------------------------
cat > "$STAGE/${NAME}/README.txt" <<TXT
cavesson ${VERSION} for macOS (${LABEL})

  Cavesson.app        desktop GUI (FLTK); run: open -a Cavesson.app --args [PATH]
  cavesson            CLI / REPL  (cavesson chat | run | sessions | config ...)
  cavesson-tui        full-screen terminal UI (run: ./cavesson tui ...)

All three front-ends share one engine and the same sessions (.agent/state.db).
The CLI and TUI binaries are self-contained single files.
TXT
if [ "$SIGNED" -eq 0 ]; then
  cat >> "$STAGE/${NAME}/README.txt" <<'TXT'

This build is not signed or notarized. On first launch use right-click > Open,
or clear the quarantine flag:
  xattr -dr com.apple.quarantine Cavesson.app
TXT
fi

log "packaging dist/${NAME}.tar.gz"
COPYFILE_DISABLE=1 tar -C "$STAGE" -czf "dist/${NAME}.tar.gz" "$NAME"
rm -rf "$STAGE"

# --- 6. Checksums -----------------------------------------------------------
write_sha256sums
cat dist/SHA256SUMS

log "done: dist/${NAME}.tar.gz"