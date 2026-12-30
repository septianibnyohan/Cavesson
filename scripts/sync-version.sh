#!/usr/bin/env bash
# Keep the version in sync across the three crates of this repository
# (Cargo.toml, tui/Cargo.toml, gui/Cargo.toml) and their Cargo.lock entries,
# so `cargo build --locked` keeps working in CI after a version bump.
#
# Usage:
#   scripts/sync-version.sh 1.5.0     # set the version everywhere
#   scripts/sync-version.sh --check   # verify they agree (exit 1 if not)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

MANIFESTS=(Cargo.toml tui/Cargo.toml gui/Cargo.toml)
LOCKFILES=(Cargo.lock tui/Cargo.lock gui/Cargo.lock)
LOCK_PKGS="cavesson cavesson-tui cavesson-gui"

die() { printf 'error: %s\n' "$*" >&2; exit 1; }

manifest_version() {
  sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$1" | head -n1
}

check() {
  local ref="" bad=0 v lv m l p
  for m in "${MANIFESTS[@]}"; do
    v="$(manifest_version "$m")"
    [ -n "$v" ] || die "cannot read version from $m"
    if [ -z "$ref" ]; then
      ref="$v"
    elif [ "$v" != "$ref" ]; then
      printf 'mismatch: %s is %s, expected %s\n' "$m" "$v" "$ref" >&2
      bad=1
    fi
  done
  for l in "${LOCKFILES[@]}"; do
    [ -f "$l" ] || continue
    for p in $LOCK_PKGS; do
      lv="$(awk -v pkg="$p" '
        $0 == "name = \"" pkg "\"" { found = 1; next }
        found && /^version = "/ { gsub(/^version = "|"$/, ""); print; exit }
      ' "$l")"
      [ -n "$lv" ] || continue
      [ "$lv" = "$ref" ] || {
        printf 'mismatch: %s (%s) is %s, expected %s\n' "$l" "$p" "$lv" "$ref" >&2
        bad=1
      }
    done
  done
  [ "$bad" -eq 0 ] || die "versions are out of sync; run: scripts/sync-version.sh $ref"
  printf 'ok: all crates at version %s\n' "$ref"
}

set_manifest_version() { # $1 = manifest, $2 = version
  local tmp
  tmp="$(mktemp)"
  awk -v new="$2" '
    BEGIN { done = 0 }
    !done && /^version[[:space:]]*=[[:space:]]*"[^"]*"/ { sub(/"[^"]*"/, "\"" new "\""); done = 1 }
    { print }
  ' "$1" > "$tmp"
  mv "$tmp" "$1"
}

set_lock_version() { # $1 = lock file, $2 = version
  local tmp
  tmp="$(mktemp)"
  awk -v new="$2" -v pkgs="$LOCK_PKGS" '
    BEGIN { n = split(pkgs, arr, " "); for (i = 1; i <= n; i++) want[arr[i]] = 1; cur = "" }
    /^name = "/ { cur = $0; sub(/^name = "/, "", cur); sub(/"$/, "", cur) }
    cur in want && /^version = "/ { sub(/"[^"]*"/, "\"" new "\""); cur = "" }
    { print }
  ' "$1" > "$tmp"
  mv "$tmp" "$1"
}

case "${1:---check}" in
  --check) check ;;
  -h|--help) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' ;;
  *)
    NEW="$1"
    [[ "$NEW" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "invalid version: $NEW"
    for m in "${MANIFESTS[@]}"; do set_manifest_version "$m" "$NEW"; done
    for l in "${LOCKFILES[@]}"; do
      if [ -f "$l" ]; then set_lock_version "$l" "$NEW"; fi
    done
    printf '==> version set to %s\n' "$NEW"
    check
    ;;
esac