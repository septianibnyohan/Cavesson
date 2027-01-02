# cavesson

<p align="center">
  <a href="https://github.com/septianibnyohan/Cavesson/actions/workflows/ci.yml"><img src="https://github.com/septianibnyohan/Cavesson/actions/workflows/ci.yml/badge.svg?branch=main" alt="Status CI (main)"></a>
  <a href="https://github.com/septianibnyohan/Cavesson/releases/latest"><img src="https://img.shields.io/github/v/release/septianibnyohan/Cavesson" alt="Rilis terbaru"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="Lisensi: MIT"></a>
</p>

**Bahasa Indonesia** · [English](README.md)

<p align="center">
  <img src="assets/demo/cavesson-demo.gif" width="760"
       alt="Demo cavesson chat: prompt -> read_file -> apply_patch -> hasil akhir">
</p>

<p align="center"><sub>
Direkam dari binary asli dengan provider <code>mock</code> (offline) —
<code>python3 scripts/record-demo.py</code> · <a href="assets/demo/cavesson-demo.png">poster PNG</a> ·
<a href="assets/demo/cavesson-tui.png">screenshot TUI</a>
</sub></p>

**Cavesson** — implementasi **Rust AI Agent Harness (CLI)** sesuai `docs/PRD.md`
(kontrak v1.x); arah v2.0 ada di `docs/PRD-2.0.md` dan spec UI/UX di `docs/ui-ux.md`.

Harness ini adalah lapisan orkestrasi CLI untuk *code editing* di repositori lokal:
cloud LLM API (OpenAI-compatible & Anthropic-compatible), built-in tools + MCP stdio,
state machine formal, event sourcing SQLite WAL, crash recovery, offline replay deterministik,
memory terisolasi per repo, dan security guard (workspace jail, approval, redaksi secret).

---

## Quick start

```bash
cargo build --release            # binary: target/release/cavesson

cd /path/to/your/repo
cavesson config                  # wizard interaktif [provider]: kind, base_url, model, api_key
# API key disimpan di ~/.config/cavesson/env (chmod 600), BUKAN di file config
# (opsi lain: cavesson config init [--repo] untuk template lengkap)

cavesson run --prompt "perbaiki test yang gagal" --mode safe
cavesson chat                       # loop interaktif (Enter kirim, Ctrl+J baris baru)
cavesson sessions list
cavesson sessions inspect <session_id>
cavesson resume <session_id> --approve-pending
cavesson replay <session_id> --mode mock --verify-hash
cavesson sessions prune --older-than 30d
cavesson mcp add rust-analyzer --command rust-analyzer
cavesson mcp test rust-analyzer
```

Tanpa API key (offline / demo / test) gunakan provider `mock`:

```bash
AGENT_MOCK_SCRIPT='[{"text":"reading","tool_calls":[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]},{"text":"done"}]' \
  cavesson run --prompt "lihat Cargo.toml" --provider mock --mode yolo
```

`AGENT_MOCK_SCRIPT` menerima array respons berurutan; setiap item:
`{"text": "...", "tool_calls": [{"name": "...", "arguments": {...}}]}`.

### Binary statis (jalan di semua distro Linux)

Binary default (`x86_64-unknown-linux-gnu`) ditautkan dinamis ke glibc dan butuh
glibc >= 2.39 (jadi **tidak** jalan di Ubuntu 20.04 / 22.04 / Debian 12). Untuk distribusi
lintas distro/versi, pakai varian **musl** yang sepenuhnya statis (tanpa dependensi glibc):

```bash
scripts/build-release.sh                                      # default: x86_64-unknown-linux-musl (statis)
TARGET=x86_64-unknown-linux-gnu scripts/build-release.sh      # varian glibc (dinamis)
# hasil: dist/cavesson-<version>-<target>.tar.gz + dist/SHA256SUMS
```

Script akan menambah rust target bila belum ada, build `--release`, strip, memverifikasi
binary benar-benar statis (`ldd` → `statically linked`), smoke test `cavesson --version`,
lalu memaket tar.gz ke `dist/` dan memperbarui `dist/SHA256SUMS`.

Kompiler C musl dicari berurutan: `$MUSL_CC` → `musl-gcc` di PATH
(`sudo apt install musl-tools`) → bootstrap otomatis: paket `musl-tools`/`musl-dev`/`musl`
dari repo distro diekstrak ke `~/.cache/cavesson-musl-tools` tanpa perlu sudo (khusus x86_64).

Build manual ekuivalen:

```bash
sudo apt install musl-tools
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
# binary: target/x86_64-unknown-linux-musl/release/cavesson
```

Verifikasi portabilitas (harus kosong / statis):

```bash
file target/x86_64-unknown-linux-musl/release/cavesson   # "static-pie linked" atau "statically linked"
ldd  target/x86_64-unknown-linux-musl/release/cavesson   # "not a dynamic executable" / "statically linked"
objdump -T target/x86_64-unknown-linux-musl/release/cavesson | grep -c GLIBC_   # 0
```

Untuk arsitektur lain (mis. ARM64) siapkan cross musl-gcc (mis. `gcc-aarch64-linux-musl`
atau zig) lalu `TARGET=aarch64-unknown-linux-musl MUSL_CC=<compiler> scripts/build-release.sh`
(perlu `llvm-strip` untuk strip).

### Rilis lintas platform (Ubuntu, Pop!_OS, Fedora, macOS, Windows)

| Platform | Dibangun di | Artefak |
| --- | --- | --- |
| Ubuntu / Pop!_OS / Debian | `ubuntu-22.04`, `ubuntu-24.04-arm` | `cavesson-<versi>-<target>.tar.gz` (musl statis), `cavesson_<versi>_<arch>.deb` |
| Fedora / RHEL | sama (pure-Rust, paket rpmbuild lintas distro) | `cavesson-<versi>-1.<arch>.rpm` |
| macOS (Intel & Apple Silicon) | `macos-13`, `macos-14` | `cavesson-<versi>-macos-<arch>.tar.gz` berisi `Cavesson.app` + CLI + TUI |
| Windows | `windows-2022` | `cavesson-<versi>-windows-x86_64.zip` berisi ketiga `.exe` |

Skrip rilis:

```bash
scripts/sync-version.sh 1.5.0            # samakan versi di 3 Cargo.toml + 3 Cargo.lock
scripts/sync-version.sh --check          # gerbang CI: gagal bila versi tidak sama
scripts/build-release.sh                 # CLI + TUI statis (musl)  -> .tar.gz
scripts/build-gui.sh                     # GUI FLTK (X11)          -> .tar.gz
scripts/build-deb.sh                     # .deb (Ubuntu/Pop!_OS/Debian)
scripts/build-rpm.sh                     # .rpm (Fedora/RHEL; butuh rpmbuild)
scripts/bundle-macos.sh                  # Cavesson.app + CLI + TUI (jalankan di macOS)
scripts/package-windows.ps1              # zip ketiga .exe (PowerShell)
scripts/build-windows-cross.sh           # zip ketiga .exe dari Linux (zig, tanpa Windows)
```

Otomasi: `.github/workflows/ci.yml` jalan di setiap push ke `main` dan setiap pull request
(job `fmt`, `clippy -D warnings`, `version`, `test` di Linux/macOS/Windows).
`.github/workflows/release.yml` jalan saat tag `v*` di-push (atau manual via
`workflow_dispatch`), memanggil `ci.yml` sebagai reusable workflow, membangun artefak di
atas lalu menerbitkan GitHub Release beserta `SHA256SUMS`. Job `publish` bergantung pada
`ci` (jadi test gagal = tidak rilis) dan memeriksa tag == versi di `Cargo.toml`
(`scripts/sync-version.sh --check`).

Catatan per platform:

- **GUI (FLTK)** — `gui/Cargo.toml` punya feature `bundled` (`--features bundled`) yang
  memakai library FLTK siap-pakai (Linux/macOS/Windows) sehingga tidak perlu cmake +
  paket dev X11. Dipakai CI untuk macOS dan Windows. Di Linux tetap butuh paket dev X11
  saat link (lihat prasyarat di `scripts/build-gui.sh`), tetapi hasil binernya hanya
  butuh `libx11-6 libglib2.0-0 libxinerama1 libxcursor1 libxfixes3 libpango-1.0-0
  libpangocairo-1.0-0 libcairo2` saat runtime.
- **macOS** — build tanpa `MACOS_SIGN_IDENTITY` masih unsigned: pengguna harus
  right-click > Open atau `xattr -dr com.apple.quarantine Cavesson.app`. Isi secret
  `MACOS_SIGN_IDENTITY` + `APPLE_ID`/`APPLE_TEAM_ID`/`APPLE_APP_PASSWORD` (plus langkah
  impor sertifikat ke keychain di workflow) untuk codesign + notarization.
- **Windows** — `cavesson-gui.exe` di-link sebagai GUI subsystem pada build release
  (tanpa jendela console). Batasan yang sama seperti di daftar Non-Goals: `run_command`
  lewat PowerShell dan pembatalan hanya `Child::kill` (Job Objects belum ada).
- **Pop!_OS** — tidak ada paket khusus; `.deb` Ubuntu dipakai langsung.
- **Cross-build Windows dari Linux** — `scripts/build-windows-cross.sh` memakai
  `cargo-zigbuild` + zig (diunduh otomatis ke `~/.cache/cavesson-tools`, tanpa sudo).
  Zig diambil dari ziglang.org dan `cargo-zigbuild` dipasang lewat `cargo install`.
  Hasilnya `x86_64-pc-windows-gnu` yang hanya bergantung pada DLL sistem (tanpa
  `libgcc`/`libwinpthread`), dengan GUI FLTK `--features bundled`.
- **Cross-build macOS dari Linux tidak didukung** — linker butuh Apple SDK
  (`framework CoreFoundation` dan kawan-kawan), yang hanya bisa diambil dari Xcode.
  Pakai macOS asli atau job `macos` di `.github/workflows/release.yml`.

---

## Perintah CLI (PRD §3.1)

| Perintah | Keterangan |
| --- | --- |
| `cavesson run --prompt "<text>" [--mode safe\|trusted\|yolo] [--max-turns N] [--json] [--timeout MS] [--provider K] [--model M] [--base-url U] [--approve-pending] [--session ID]` | Sesi baru |
| `cavesson chat [--session ID] [--continue] [--mode safe\|trusted\|yolo] [--max-turns N] [--json] [--provider K] [--model M] [--approve-pending]` | Loop interaktif multi-episode (lihat bagian *Mode chat interaktif*) |
| `cavesson resume <session_id> [--approve-pending] [--max-turns N] [--json]` | Lanjut dari checkpoint terakhir |
| `cavesson replay <session_id> --mode mock\|live [--verify-hash] [--json]` | Rekonstruksi sesi |
| `cavesson sessions list \| inspect <id> \| prune [--older-than 30d] [--json]` | Manajemen sesi |
| `cavesson config [--repo \| --global] \| config init [--force] [--repo] \| validate \| show` | `config` tanpa subcommand = wizard `[provider]` (kind, base_url, model, api_key); default update `.agent/config.toml` bila ada, else global `~/.cavesson/config.toml` |
| `cavesson mcp list \| add <name> --command C [--arg A]... [--timeout-ms N] \| test <name> \| remove <name>` | MCP allowlist (stdio) |

### Mode chat interaktif (`cavesson chat`)

Satu sesi chat = satu thread percakapan berisi banyak **episode** (1 prompt → jawaban
final/cancel/fail). Setiap prompt dilanjutkan dari history checkpoint terakhir, jadi konteks
percakapan tetap tersambung tanpa keluar dari CLI:

```bash
cavesson chat                         # sesi chat baru
cavesson chat --session <id>          # lanjutkan sesi chat tertentu
cavesson chat --continue              # lanjutkan sesi chat terakhir di repo ini
cavesson chat --json                  # output JSONL (non-interaktif; stdin 1 baris = 1 prompt)
```

**Key binding (TTY):**

| Tombol | Aksi |
| --- | --- |
| `Enter` | kirim prompt (buffer multi-baris dikirim utuh) |
| `Ctrl+J` | **sisipkan baris baru** (multi-line, seperti Goose) — baris kontinuasi `  │ ` |
| `Ctrl+C` | saat idle: bersihkan input; saat episode berjalan: **cancel episode** (graceful checkpoint), REPL tetap hidup; Ctrl+C kedua: keluar (130) |
| `Ctrl+D` | keluar saat prompt kosong |
| `Ctrl+R` / `↑` `↓` | pencarian / navigasi history prompt (`~/.local/share/cavesson/history`, 0600, secret diredaksi) |

Fallback multi-line bila terminal mengirim CR untuk Ctrl+J: set
`[interactive].newline_key = "backslash-enter"` (akhiri baris dengan `\` lalu Enter) atau
`"alt+enter"`. Paste multi-baris (bracketed paste) masuk sebagai newline literal, bukan submit.

**Slash commands:** `/help`, `/exit` (`/quit`), `/new` (`/clear`), `/session`, `/sessions`,
`/resume <id>`, `/mode [safe|trusted|yolo]`, `/model [name]`, `/cost`, `/context`,
`/compact`, `/config`, `/mcp`, `/replay <id>`, `/export [path]`.

**Approval di chat (mode safe/trusted):** saat tool butuh konfirmasi, jawab `y` (sekali),
`a` (selalu allow tool itu untuk sesi ini), atau `n`/apa pun (tolak). Prompt yang gagal
(mis. approval ditolak → exit 5, atau `max_turns` tercapai → exit 4) tidak menutup REPL —
episode berikutnya tetap bisa dijalankan. `--max-turns` berlaku per episode.

**Status sesi:** selama chat berjalan sesi berstatus `awaiting_input`; `/exit`, `Ctrl+D`, atau
EOF menutup sesi (`completed`). Sesi chat tidak bisa di-resume lewat `cavesson resume`; gunakan
`cavesson chat --session <id>`. `cavesson run --prompt` (one-shot) tidak berubah perilakunya.

**Konfigurasi `[interactive]`** (opsional, ada di template `cavesson config init`):

```toml
[interactive]
ui = "pretty"                 # plain | pretty
color = "auto"                # auto | always | never
spinner = true
multiline = true              # Enter kirim, Ctrl+J baris baru
newline_key = "ctrl+j"        # ctrl+j | alt+enter | backslash-enter
history_size = 1000
history_file = ""             # kosong = ~/.local/share/cavesson/history
show_usage_footer = true      # footer turn/token/cost per episode
```

Di non-TTY (pipe/CI) editor dinonaktifkan: stdin dibaca satu baris = satu prompt, sehingga
bisa diuji dan diskrip (lihat `tests/chat_integration.rs`).

### Contoh: provider DeepSeek

DeepSeek menyediakan API OpenAI-compatible, jadi pakai `kind = "openai"` dengan `base_url` DeepSeek:

```toml
# ~/.cavesson/config.toml (global) atau .agent/config.toml (repo)
[provider]
kind = "openai"
base_url = "https://api.deepseek.com/v1"
model = "deepseek-flash"          # lihat daftar model: curl https://api.deepseek.com/models -H "Authorization: Bearer $DEEPSEEK_API_KEY"
api_key_env = "DEEPSEEK_API_KEY"  # isi key di env, bukan di file ini
```

```bash
export DEEPSEEK_API_KEY=sk-...    # atau simpan di ~/.config/cavesson/env (chmod 600) lalu `source` dari ~/.bashrc
cavesson run --prompt "perbaiki test gagal" --mode safe
```

Fallback provider hanya diaktifkan bila API key-nya ada di environment; jika tidak, fallback di-skip.
Set `provider.context_window` (token) agar budget konteks diturunkan otomatis dari jendela model
(mis. `context_window = 1048576` untuk `deepseek-flash`).

### Budget konteks & kompaksi

`[context].max_tokens` bersifat opsional. Bila tidak diset, budget kerja diturunkan dari
`provider.context_window / 2` (default window 128K → 64K, di-clamp ke [2048, 128000]).
Set `max_tokens` eksplisit bila ingin budget tetap.

Kompaksi bersifat budget-aware:

- tail yang dipertahankan dipilih berdasarkan perkiraan token (setengah target threshold),
  bukan jumlah pesan tetap;
- ringkasan berisi digest tool (`call nama(args)` dan `result ... -> N chars: preview`) serta
  pesan tugas awal dipertahankan verbatim, sehingga model tidak mengulang baca file yang sama;
- output tool yang terlalu besar dipotong head/tail sampai konteks hasil kompaksi benar-benar
  di bawah threshold (kompaksi tidak lagi berulang tiap turn);
- pasangan `assistant(tool_calls)` ↔ `tool` selalu dijaga, dan riwayat diperbaiki
  (`fix_tool_pairing`) sebelum setiap request;
- pada turn terakhir (`max_turns`), tools dinonaktifkan dan model diminta memberi jawaban akhir,
  agar sesi selesai dengan jawaban (exit 0) bukan terpotong di tengah tool loop (exit 4).

### Precedence konfigurasi (PRD §3.2)

`CLI flags` → `env` (`AGENT_MODE`, `AGENT_PROVIDER`, `AGENT_MODEL`, `AGENT_BASE_URL`,
`AGENT_MAX_TURNS`, `AGENT_TIMEOUT_MS`, `AGENT_LOG_LEVEL`, `AGENT_OTLP_ENDPOINT`, `AGENT_API_KEY`)
→ `.agent/config.toml` (repo) → `~/.cavesson/config.toml` (global) → defaults internal.

API key tidak pernah ditulis ke config/SQLite/log/trace; config hanya menyebut nama env var
(`provider.api_key_env`). Menaruh `api_key` di file config ditolak (exit 2). Jalankan
`cavesson config` untuk wizard interaktif (`kind`, `base_url`, `model`, `api_key`). `kind`
menerima `openai`, `anthropic`, `deepseek`, `openrouter`, `groq`, `gemini`, atau `mock`
(provider OpenAI-compatible disimpan sebagai `kind = "openai"` dengan `base_url` preset).
Key yang diisi disimpan ke `~/.config/cavesson/env` (mode 0600) sebagai variabel environment
milik provider, lalu otomatis dimuat saat startup (env var yang sudah ada di shell tetap menang):

| Provider | Variabel env |
| --- | --- |
| OpenAI | `OPENAI_API_KEY` |
| Anthropic | `ANTHROPIC_API_KEY` |
| DeepSeek | `DEEPSEEK_API_KEY` |
| OpenRouter | `OPENROUTER_API_KEY` |
| Groq | `GROQ_API_KEY` |
| Gemini | `GOOGLE_API_KEY` |

Lihat `cavesson config init [--repo]` untuk template lengkap.

### Exit code (PRD §3.4)

| Code | Makna |
| --- | --- |
| `0` | Sesi selesai sukses |
| `1` | Kesalahan fatal / internal |
| `2` | Argumen CLI atau konfigurasi tidak valid |
| `3` | Dibatalkan pengguna (SIGINT/SIGTERM) setelah graceful checkpoint |
| `4` | Batas `max_turns`, `timeout`, atau `cost_budget` tercapai |
| `5` | Pelanggaran keamanan / approval ditolak |
| `6` | Validasi hash gagal (`replay --verify-hash`) |

---

## Peta implementasi PRD → kode

| PRD | Modul | Isi |
| --- | --- | --- |
| §3 CLI & config | `src/main.rs`, `src/config.rs`, `src/error.rs` | clap subcommand, merge config berlapis, validasi, exit code |
| §4 Security | `src/security.rs` | `WorkspaceJail` (canonical path + symlink escape), approval matrix, `SecretRedactor` (API key/Bearer/AWS/JWT/assignment, env sensitif), `sanitize_env` |
| §5 Model routing | `src/llm.rs` | `LlmProvider` trait; adapter OpenAI-compatible & Anthropic-compatible (SSE streaming, tool-call fragment accumulation); `ModelRouter` retry exponential backoff+jitter (base 500ms, ×2, max 3), fallback hanya untuk 429/5xx/timeout/connection/stream reset (400 tidak), budget `max_input_tokens`/`max_output_tokens`/`max_cost_usd`, pengukuran `ttft_provider_ms` & `ttft_local_overhead_ms` |
| §6 Tools | `src/tools.rs`, `src/patch.rs`, `src/schema.rs` | `AgentTool` trait; `read_file`, `list_dir`, `search_code` (gitignore-aware), `apply_patch` transaksional, `run_command`; validator JSON Schema; output truncation head+tail 32KB; process-group SIGTERM→SIGKILL |
| §7 State machine & event sourcing | `src/agent.rs`, `src/store.rs` | `State`/`StateMachine` (transisi formal + jalur legal), event log append-only, checkpoint, journal `tool_calls`, idempotency, `ambiguous_after_crash` |
| §8 Replay | `src/replay.rs` | `replay_mock` (nol network, nol mutasi repo, verifikasi SHA-256, timestamp dinormalkan), `replay_live` (peringatan eksplisit + diff terhadap trace) |
| §9 Memory | `src/memory.rs`, `src/store.rs` | `WorkingContext` (kompaksi token budget), `MemoryManager` episodic per `repo_hash` + TTL (default 30 hari), tabel `semantic_chunks` disiapkan untuk v1.1 |
| §10 Observability & cancel | `src/observe.rs`, `src/main.rs`, `src/tools.rs` | tracing JSON + writer yang meredaksi setiap baris log, retensi 14 hari, OTLP exporter non-blocking (drop/fallback ke log lokal), `CancellationToken` untuk SIGINT/SIGTERM + grace period 5 detik + watchdog |
| §4.3 MCP | `src/mcp.rs` | klien stdio JSON-RPC (initialize, tools/list, tools/call), allowlist config, env sanitization (`env_allowlist`), timeout + kill process group, tool namespaced `mcp__<server>__<tool>` |

### `apply_patch` transaksional

1. Parse unified diff multi-file (`---`/`+++`/`@@`), path relatif repo.
2. Stage setiap file ke `.agent/staging/<tx_id>/new/` + backup ke `backup/`, sambil memvalidasi:
   path jail, UTF-8, penolakan file binary (NUL byte), batas `max_patch_bytes`, konsistensi newline
   (CRLF dipertahankan, campuran CRLF/LF ditolak), konflik konteks hunk.
3. Commit berurutan dengan `write_atomic` (temp + rename) dan journal backup.
4. Jika satu commit gagal → seluruh file yang sudah ter-commit di-rollback (restore backup / hapus file baru).
5. `manifest.json` berisi checksum tiap file (`sha256_before`/`sha256_after`).

### Crash recovery & resume

- Event log (`events`) adalah *source of truth*; checkpoint menyimpan snapshot percakapan + turn.
- Setiap tool call punya `tool_call_id` + baris journal `tool_calls` (`started` → `completed`/`failed`).
- Saat `cavesson resume`:
  - tool yang sudah `completed` **tidak pernah dieksekusi ulang** — hasil dari SQLite diputar ulang ke riwayat (`replayed_from_store`);
  - tool read-only yang terputus (`started`) dijalankan ulang otomatis;
  - tool mutating yang terputus ditandai `ambiguous_after_crash` dan meminta konfirmasi
    (`--approve-pending` untuk auto-approve; non-interaktif tanpa flag = ditolak).

---

## Struktur proyek

```
Cargo.toml            # bin `cavesson`, lib `cavesson`
src/
  main.rs             # CLI (clap) + dispatch + signal handler
  chat.rs             # lapisan CLI `cavesson chat` (editor Ctrl+J, pipe/JSONL, sinyal)
  engine.rs           # SATU mesin untuk CLI/TUI/GUI: ChatOptions, slash command, episode, Engine (event sink), parse_launch_args
  agent.rs            # state machine, agent loop, approval, checkpoint, resume, cancel, episode chat
  config.rs           # Config, precedence, repo_hash, template config
  error.rs            # HarnessError + exit code contract
  llm.rs              # provider trait, OpenAI/Anthropic adapters, MockProvider, ModelRouter
  tools.rs            # AgentTool trait, registry, 5 built-in tools, run_command sandbox
  patch.rs            # unified diff parser + apply transaksional + rollback
  schema.rs           # JSON Schema validator subset
  security.rs         # WorkspaceJail, approval matrix, SecretRedactor, sanitize_env
  store.rs            # SQLite WAL schema + semua query
  memory.rs           # WorkingContext + MemoryManager
  mcp.rs              # MCP stdio client + hub + config editing
  replay.rs           # replay mock/live
  observe.rs          # tracing JSON redaksi, retensi, OTLP fallback, p95
  util.rs             # sha256, truncation, id, waktu
tests/
  cli_integration.rs  # 30 integration test one-shot/AC (menjalankan binary `cavesson` sungguhan)
  chat_integration.rs # 12 test `cavesson chat` (multi-episode, slash, SIGINT, PTY Ctrl+J)
  engine_integration.rs # 7 test `engine::Engine` yang dipakai TUI dan GUI (event, approval, slash, sesi)
scripts/
  build-release.sh    # build binary statis musl + strip + verifikasi + paket dist/ + SHA256SUMS
  generate-brand-assets.py  # generate assets/ (icon, logo, favicon, preview)
  record-demo.py      # rekam demo GIF + screenshot TUI dari binary asli (butuh ffmpeg)
assets/demo/
  cavesson-demo.gif   # demo `cavesson chat` (README, atas)
  cavesson-demo.png   # poster frame / fallback statis
  cavesson-tui.png    # screenshot TUI layar penuh (dialog approval)
```

---

## Testing

```bash
cargo test                      # 82 unit + 1 bin + 52 integration test
cargo clippy --all-targets      # bersih tanpa warning
```

Integration test memetakan acceptance criteria PRD §11:

| AC | Test |
| --- | --- |
| 1. Code editing E2E | `ac1_code_editing_end_to_end` |
| 2. Schema validation gate | `ac2_schema_validation_blocks_tool_and_recovers`, `ac2_schema_validation_fails_controlled_after_three_attempts`, `malformed_and_nested_tool_arguments_are_rejected_without_execution` |
| 3. Crash recovery & idempotency | `ac3_crash_recovery_skips_completed_and_asks_for_ambiguous_mutating_tool`, `ac3_resume_with_approve_pending_reruns_ambiguous_tool` |
| 4. Replay determinism | `ac4_mock_replay_is_deterministic_and_does_not_touch_repo`, `ac4_tampered_trace_fails_hash_verification_with_exit_6` |
| 5. Memory isolation & TTL | `ac5_episodic_memory_isolated_per_repo_and_respects_ttl` + unit test di `store.rs`/`memory.rs` |
| 6. Security & traversal | `ac6_path_traversal_is_blocked_and_logged`, `ac6_symlink_escape_is_blocked`, `ac6_apply_patch_cannot_escape_workspace` |
| 7. Graceful cancel | `ac7_sigint_cancels_gracefully_with_exit_3_and_clean_db` (exit 3, `PRAGMA integrity_check`, tanpa orphan process) |
| MCP | `mcp_add_test_call_and_env_sanitization`, `mcp_timeout_kills_server_process` |

Unit test mencakup: path canonicalization & symlink escape, secret redactor, `apply_patch`
(termasuk simulasi gagal commit → rollback, binary, traversal, CRLF), truncation, validator JSON
Schema, router retry/fallback/budget (termasuk 400 tidak memicu fallback), SSE decoder,
state machine (transisi legal & ilegal), episodic memory isolation/TTL, dan retensi log.

---

## Antarmuka: CLI loop, TUI, dan GUI

Ketiganya memakai satu mesin yang sama (`src/engine.rs`): `ChatOptions`, parser + eksekutor
slash command, eksekusi episode, approval, dan penyimpanan SQLite identik, jadi sesi bisa
dilanjutkan di antarmuka mana pun (`cavesson chat --session <id>`).

* `src/engine.rs` — mesinnya: dipakai TUI/GUI lewat `engine::Engine`, dipakai CLI langsung.
* `src/chat.rs` — **bukan** duplikat mesin: hanya lapisan CLI (rustyline/editor, pipe, JSONL,
  handler sinyal) yang memanggil `engine::{parse_slash, handle_slash, run_episode}`.

| Antarmuka | Folder | Jalankan | Catatan |
|---|---|---|---|
| CLI loop | `src/chat.rs` (lapisan CLI) | `cavesson chat` | REPL baris; mendukung pipe dan `--json`; semua logika di `src/engine.rs` |
| TUI | `tui/` | `cavesson tui` atau `cavesson-tui` | layar penuh (ratatui): riwayat, scroll, dialog approval, Tab melengkapi `/command` |
| GUI | `gui/` | `cd gui && cargo run --release -- [PATH] [--mode yolo]` | FLTK (X11 native), sidebar sesi, dialog approval |

`tui/` dan `gui/` adalah crate terpisah (workspace sendiri) agar binary `cavesson` tetap kecil dan
tanpa dependensi ratatui / FLTK / X11.

### Tampilan TUI (layar penuh)

![cavesson tui — layar penuh dengan dialog approval](assets/demo/cavesson-tui.png)

Dialog approval di atas muncul saat mode `safe`/`trusted` meminta konfirmasi tool mutating
(`y` sekali · `a` selalu untuk sesi ini · `n` tolak). Gambar dihasilkan dari buffer ratatui
sungguhan (`tui/examples/screenshot.rs`), jadi persis sel yang digambar TUI.

**TUI** — build lalu taruh di sebelah binary utama agar `cavesson tui` menemukannya:

```bash
cargo build --release                                   # target/release/cavesson
cargo build --release --manifest-path tui/Cargo.toml    # tui/target/release/cavesson-tui
cp tui/target/release/cavesson-tui target/release/      # opsional: untuk `cavesson tui`
cavesson tui --mode yolo        # = cavesson-tui --mode yolo (opsi sama: --session, --continue, --model, ...)
```

Tombol: `Enter` kirim · `Ctrl+J` / `\`+`Enter` baris baru · `Esc`/`Ctrl+C` batalkan turn ·
`PgUp`/`PgDn`/mouse scroll · `Tab` lengkapi `/command` · `Ctrl+D` keluar · approval `y` / `a` (selalu) / `n`.

**GUI (FLTK)** — prasyarat build Linux (X11/XWayland, cmake, C++):
`sudo apt install cmake g++ make pkg-config libx11-dev libxft-dev libxinerama-dev libxcursor-dev libxfixes-dev libxext-dev libxrender-dev libfontconfig1-dev libfreetype-dev libpng-dev zlib1g-dev libpango1.0-dev libcairo2-dev libglib2.0-dev`.
Lalu `cd gui && cargo run --release -- [PATH] [--mode safe|trusted|yolo]`, atau build paket dengan
`scripts/build-gui.sh` (`dist/cavesson-gui-<versi>-<host>.tar.gz`) / `scripts/build-deb.sh` (`.deb`).

Saat keluar, ketiganya mencetak ringkasan sesi beserta perintah untuk melanjutkannya.

## Batasan v1.0 (sesuai Non-Goals / roadmap PRD)

- **Semantic retrieval** (embedding, `semantic_chunks`) ditunda ke v1.1 — tabel SQLite sudah disiapkan.
- **MCP** hanya transport `stdio`; HTTP/SSE + OAuth/mTLS adalah v1.1.
- **OTLP** memakai exporter HTTP/JSON minimal non-blocking; kegagalan selalu di-drop ke log lokal.
- **Kompresi payload trace & benchmark TTFT** adalah v1.1.
- Windows: `run_command` memakai PowerShell dan kill via `Child::kill` (Job Objects belum diimplementasikan);
  disarankan WSL2 Ubuntu.
- Antarmuka: CLI (`chat`, `run`, ...), TUI layar penuh (`cavesson tui`) dan GUI desktop FLTK (`gui/`). Tidak ada UI Web/remote.
