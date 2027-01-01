# cavesson v1.6.1 — Release Notes

Tanggal: 2027-01-01

## Ringkasan

Rilis pemeliharaan: pemisahan modul `engine`, replatform rustyline di balik
feature flag, pelaporan status terminal OSC 7501, dan draf dokumen desain 2.0.
Perilaku CLI/TUI/GUI untuk pengguna akhir tidak berubah.

## Perubahan utama

- **`src/engine.rs` dipecah jadi modul** (`events`, `commands`, `episode`,
  `driver`) mengikuti pola modul `agent`/`cli`. API publik engine tetap sama
  (`ChatOptions`, `Engine`, `run_episode`, slash commands).
- **rustyline pindah ke feature `interactive`** (default aktif): konsumen dengan
  `default-features = false` (dipakai tui/ dan gui/) tidak lagi mengompilasi
  rustyline sama sekali.
- **Tokio diperuncing**: dari `features = ["full"]` ke hanya fitur yang dipakai
  (mengurangi compile time semua downstream crate).
- **OSC 7501 status reporting** (`src/agent/status.rs`): cavesson melapor status
  program (idle/working/clear) ke orkestrator terminal seperti Herdr; direkam saat
  sesi chat dibuka, episode/run/resume berjalan, dan dibersihkan saat REPL ditutup.
- **Dokumen 2.0 (draft)**: `docs/PRD-2.0.md` dan `docs/ui-ux.md` baru; `FSD.md`,
  `SDD.md`, `TRD.md` diperbarui. Spec UI/UX web preview ada di `ui/`.

## Kompatibilitas

Tidak ada perubahan format session, config, env var `AGENT_*`, atau exit code.
Pengguna library `cavesson` langsung: module `chat` kini hanya tersedia dengan
feature `interactive` (default aktif, jadi build default tidak terpengaruh);
struct `Agent` mendapat field baru `status`.

## Verifikasi

- `scripts/sync-version.sh --check` ok di 1.6.1.
- Test suite penuh hijau: main crate 133 test, TUI 13, GUI 3.
