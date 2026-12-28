# rust-agent-harness (`agent`)

Implementasi **Rust AI Agent Harness (CLI)** sesuai `docs/product.md` (PRD v1.1) dan mockup visual
`docs/rust_ai_agent_harness_cli_v1_2_web_mockup.html`.

Harness ini adalah lapisan orkestrasi CLI untuk *code editing* di repositori lokal:
cloud LLM API (OpenAI-compatible & Anthropic-compatible), built-in tools + MCP stdio,
state machine formal, event sourcing SQLite WAL, crash recovery, offline replay deterministik,
memory terisolasi per repo, dan security guard (workspace jail, approval, redaksi secret).

---

## Quick start

```bash
cargo build --release            # binary: target/release/agent

cd /path/to/your/repo
agent config init                # tulis .agent/config.toml (template)
export AGENT_API_KEY=sk-...      # API key TIDAK pernah disimpan di file config

agent run --prompt "perbaiki test yang gagal" --mode safe
agent sessions list
agent sessions inspect <session_id>
agent resume <session_id> --approve-pending
agent replay <session_id> --mode mock --verify-hash
agent sessions prune --older-than 30d
agent mcp add rust-analyzer --command rust-analyzer
agent mcp test rust-analyzer
```

Tanpa API key (offline / demo / test) gunakan provider `mock`:

```bash
AGENT_MOCK_SCRIPT='[{"text":"reading","tool_calls":[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]},{"text":"done"}]' \
  agent run --prompt "lihat Cargo.toml" --provider mock --mode yolo
```

`AGENT_MOCK_SCRIPT` menerima array respons berurutan; setiap item:
`{"text": "...", "tool_calls": [{"name": "...", "arguments": {...}}]}`.

---

## Perintah CLI (PRD §3.1)

| Perintah | Keterangan |
| --- | --- |
| `agent run --prompt "<text>" [--mode safe\|trusted\|yolo] [--max-turns N] [--json] [--timeout MS] [--provider K] [--model M] [--base-url U] [--approve-pending] [--session ID]` | Sesi baru |
| `agent resume <session_id> [--approve-pending] [--max-turns N] [--json]` | Lanjut dari checkpoint terakhir |
| `agent replay <session_id> --mode mock\|live [--verify-hash] [--json]` | Rekonstruksi sesi |
| `agent sessions list \| inspect <id> \| prune [--older-than 30d] [--json]` | Manajemen sesi |
| `agent config init [--force] \| validate \| show` | Manajemen konfigurasi |
| `agent mcp list \| add <name> --command C [--arg A]... [--timeout-ms N] \| test <name> \| remove <name>` | MCP allowlist (stdio) |

### Contoh: provider DeepSeek

DeepSeek menyediakan API OpenAI-compatible, jadi pakai `kind = "openai"` dengan `base_url` DeepSeek:

```toml
# .agent/config.toml
[provider]
kind = "openai"
base_url = "https://api.deepseek.com/v1"
model = "deepseek-flash"          # lihat daftar model: curl https://api.deepseek.com/models -H "Authorization: Bearer $DEEPSEEK_API_KEY"
api_key_env = "DEEPSEEK_API_KEY"  # isi key di env, bukan di file ini
```

```bash
export DEEPSEEK_API_KEY=sk-...    # atau simpan di ~/.config/agent/env (chmod 600) lalu `source` dari ~/.bashrc
agent run --prompt "perbaiki test gagal" --mode safe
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
→ `.agent/config.toml` (repo) → `~/.config/agent/config.toml` (global) → defaults internal.

API key tidak pernah ditulis ke config/SQLite/log/trace; config hanya menyebut nama env var
(`provider.api_key_env`). Menaruh `api_key` di file config ditolak (exit 2). Lihat
`agent config init` untuk template lengkap.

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
- Saat `agent resume`:
  - tool yang sudah `completed` **tidak pernah dieksekusi ulang** — hasil dari SQLite diputar ulang ke riwayat (`replayed_from_store`);
  - tool read-only yang terputus (`started`) dijalankan ulang otomatis;
  - tool mutating yang terputus ditandai `ambiguous_after_crash` dan meminta konfirmasi
    (`--approve-pending` untuk auto-approve; non-interaktif tanpa flag = ditolak).

---

## Struktur proyek

```
Cargo.toml            # bin `agent`, lib `harness`
src/
  main.rs             # CLI (clap) + dispatch + signal handler
  agent.rs            # state machine, agent loop, approval, checkpoint, resume, cancel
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
  cli_integration.rs  # 26 integration test (menjalankan binary `agent` sungguhan)
```

---

## Testing

```bash
cargo test                      # 64 unit + 1 bin + 30 integration test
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

## Batasan v1.0 (sesuai Non-Goals / roadmap PRD)

- **Semantic retrieval** (embedding, `semantic_chunks`) ditunda ke v1.1 — tabel SQLite sudah disiapkan.
- **MCP** hanya transport `stdio`; HTTP/SSE + OAuth/mTLS adalah v1.1.
- **OTLP** memakai exporter HTTP/JSON minimal non-blocking; kegagalan selalu di-drop ke log lokal.
- **Kompresi payload trace & benchmark TTFT** adalah v1.1.
- Windows: `run_command` memakai PowerShell dan kill via `Child::kill` (Job Objects belum diimplementasikan);
  disarankan WSL2 Ubuntu.
- Antarmuka hanya CLI (tidak ada GUI/Web).
