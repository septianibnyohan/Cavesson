# cavesson v1.6.0 — Release Notes

Tanggal: 2026-12-31

## Ringkasan

Rilis refactor internal: **satu mesin chat** untuk semua antarmuka. Seluruh logika
slash command, `ChatOptions`, dan eksekusi episode dipindah dari `src/chat.rs` ke
`src/engine.rs`, sehingga CLI, TUI, dan GUI benar-benar berjalan di atas kode yang sama.
Perilaku pengguna tidak berubah.

## Perubahan utama

- `src/engine.rs` kini memuat dua lapisan:
  1. *shared chat layer* — `ChatOptions`, parser + eksekutor slash command
     (`parse_slash`, `handle_slash`), `run_episode`, `SessionApprover`;
  2. `Engine` — driver UI-agnostic untuk TUI/GUI seperti sebelumnya.
- `src/chat.rs` tinggal lapisan terminal/CLI: editor rustyline (Ctrl+J), dukungan
  pipe dan `--json`, handler sinyal. Bukan duplikat mesin lagi (~650 baris lebih ringkas).
- `init_observability` dan `log_dir` pindah ke modul `observe`.
- TUI memakai `engine::ChatOptions` bersama CLI dan GUI.
- `tests/engine_integration.rs`: 7 test integration `engine::Engine` (event stream,
  approval round-trip, slash commands, sesi, penolakan approval, request saat sibuk).

## Kompatibilitas

API library berpindah (`chat::ChatOptions` → `engine::ChatOptions`) tanpa alias
sementara — hanya memengaruhi pengguna library `cavesson` langsung; CLI, TUI, GUI,
format session, config, env var `AGENT_*`, dan exit code tidak berubah.