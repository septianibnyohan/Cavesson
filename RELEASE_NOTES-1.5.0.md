# cavesson v1.5.0 — Release Notes

Tanggal: 2026-12-30

## Ringkasan

Rilis pertama yang punya **artefak untuk semua platform**: Linux (tar.gz + `.deb` + `.rpm`),
macOS (`Cavesson.app` + CLI + TUI) dan Windows (ketiga `.exe`), semuanya dibangun otomatis
oleh GitHub Actions saat tag `v*` di-push.

## Fitur baru

### Pipeline rilis lintas platform (`.github/workflows/release.yml`)
- Job `test` menjalankan `cargo test` di Linux, macOS dan Windows
  (Linux memblokir rilis; macOS/Windows dilaporkan lewat `continue-on-error`).
- Job `linux` (`x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`): tar.gz statis,
  `.deb` (Ubuntu/Debian/Pop!_OS) dan `.rpm` (Fedora/RHEL).
- Job `macos` (`macos-14`): `Cavesson.app` universal (Intel + Apple Silicon, `lipo`) + CLI + TUI.
- Job `windows` (`windows-2022`): zip berisi `cavesson.exe`, `cavesson-tui.exe`, `cavesson-gui.exe`.
- Job `publish`: mengumpulkan semua artefak + `SHA256SUMS` ke GitHub Release; gagal bila
  tag tidak sama dengan versi di `Cargo.toml`.

### Skrip rilis
- `scripts/sync-version.sh <versi>` — samakan versi di tiga `Cargo.toml` dan tiga
  `Cargo.lock`; `--check` dipakai sebagai gerbang CI.
- `scripts/build-rpm.sh` — `.rpm` dari `rpmbuild` (spec di-generate, tanpa COPR).
- `scripts/bundle-macos.sh` — bundel `Cavesson.app` (Info.plist, `AppIcon.icns`,
  `lipo` universal opsional, codesign + notarytool opsional).
- `scripts/package-windows.ps1` — zip ketiga `.exe` dari Windows.
- `scripts/build-windows-cross.sh` — zip ketiga `.exe` **dari Linux** memakai
  `cargo-zigbuild` + zig (tanpa sudo, tanpa Windows).

### GUI (FLTK)
- `gui/Cargo.toml`: feature `bundled` (`--features bundled`) memakai library FLTK
  siap-pakai untuk Linux/macOS/Windows → tidak perlu cmake + paket dev X11.
- `cavesson-gui.exe` di-link sebagai GUI subsystem pada build release (tanpa jendela console).

## Perbaikan bug

- `scripts/build-deb.sh`: `Depends` kini menyertakan `libglib2.0-0` (`libgobject-2.0.so.0`
  yang ditaut FLTK lewat Pango sebelumnya tidak dideklarasikan).
- `scripts/build-deb.sh`: default `TARGET` mengikuti arsitektur host (sebelumnya
  hardcode `x86_64`, sehingga gagal di arm64).
- Release notes dicari di root repo (`RELEASE_NOTES-<versi>.md`) karena `dist/` di-gitignore.

## Arsip

| Arsip | Isi | Kompatibilitas |
| --- | --- | --- |
| `cavesson-1.5.0-x86_64-unknown-linux-musl.tar.gz` | `cavesson`, `cavesson-tui` | static-pie, semua distro Linux x86_64 |
| `cavesson_1.5.0_amd64.deb` | ketiga front-end + desktop entry + ikon | Ubuntu, Pop!_OS, Debian |
| `cavesson-1.5.0-1.x86_64.rpm` | ketiga front-end | Fedora, RHEL |
| `cavesson-1.5.0-macos-universal.tar.gz` | `Cavesson.app`, `cavesson`, `cavesson-tui` | macOS 11+, Intel + Apple Silicon |
| `cavesson-1.5.0-windows-x86_64.zip` | ketiga `.exe` + ikon | Windows 10/11 |
| `SHA256SUMS` | checksum semua arsip | |

## Kompatibilitas

Tidak ada perubahan breaking. Format SQLite/session/replay, konfigurasi, env var `AGENT_*`,
dan exit code tidak berubah.