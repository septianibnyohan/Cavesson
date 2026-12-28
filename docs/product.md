# Product Requirements Document (PRD): Rust AI Agent Harness (CLI)

**Versi:** 1.1 (Baseline Implementasi)

**Status:** Ready for Engineering Review

**Target Platform:** CLI (Linux, macOS, Windows 11 via PowerShell & WSL2 Ubuntu)

**Bahasa/Runtime:** Rust (async dengan `tokio`)

---

## 1. Tujuan, Persona, dan Ruang Lingkup Bertahap

### 1.1 Latar Belakang & Tujuan

Developer membutuhkan *AI agent harness* berbasis CLI yang ringan, cepat, aman, dan deterministik untuk membantu tugas **code editing** di repositori lokal. Harness ini menjadi lapisan orkestrasi antara *cloud LLM API*, *tool* lokal maupun eksternal (via MCP), serta penyimpanan *state* lokal berbasis SQLite yang mendukung *crash recovery*, *offline replay*, dan auditabilitas penuh.

### 1.2 Target Persona

* **Primary Persona:** Software Engineer / Backend & Fullstack Developer yang bekerja di terminal, akrab dengan Git, dan membutuhkan agen *code editing* yang presisi, aman, dan dapat di-*debug* secara offline.

### 1.3 Pembagian Delivery (MVP v1.0 vs v1.1)

| Fase | Ruang Lingkup |
| --- | --- |
| **MVP v1.0** | • CLI contract (`run`, `resume`, `replay`, `sessions`, `config`, `mcp`)<br>

<br>• Built-in tools: `read_file`, `list_dir`, `search_code`, `apply_patch` (transaksional), `run_command` (aman & terisolasi)<br>

<br>• *Cloud LLM routing* dengan JSON Schema validation, retry, fallback, & budget cap<br>

<br>• *State machine* formal + SQLite WAL (*event sourcing* + *checkpoint* + *idempotency*)<br>

<br>• *Offline replay* (`mock` dan `live`)<br>

<br>• *Working context* & *episodic memory* (terisolasi per `repo_hash` + TTL)<br>

<br>• *Security & Trust Model*, redaksi secret, *graceful cancellation*, serta *structured logging*/OTLP |
| **v1.1** | • *Semantic retrieval* (`semantic_chunks` + embedding provider)<br>

<br>• Integrasi MCP lanjutan (HTTP/SSE dengan OAuth/mTLS, *dynamic resource subscription*)<br>

<br>• Kompresi payload *trace* SQLite & *benchmark* TTFT lokal |

### 1.4 Non-Goals

* Tidak menyediakan antarmuka grafis (GUI/Web/Desktop).
* Tidak mendukung *distributed multi-node execution* atau sinkronisasi *state* antar mesin.
* Tidak mengelola *fine-tuning* atau *hosting* model LLM lokal pada v1.0.

---

## 2. Arsitektur Tingkat Tinggi

```mermaid
flowchart TD
    CLI["CLI (clap / Ctrl+C / --json)"] --> SM["Agent Loop & Formal State Machine"]
    SM --> Router["Model Router (Provider Adapter, Retry, Budget)"]
    SM --> Sec["Security Guard (Workspace Jail, Approval, Redaction)"]
    Sec --> ToolReg["Tool Registry (Rust Trait + MCP Client)"]
    SM --> Mem["Memory Manager (Working + Episodic; v1.1 Semantic)"]
    SM --> Store["SQLite WAL (Event Log, Checkpoints, Traces)"]
    SM --> Otel["Observability (JSON Logs, Metrics, OTLP)"]
    ToolReg --> FS["Local Repo (Transactional Patch & run_command)"]
    ToolReg --> MCP["External MCP Servers (stdio / SSE)"]

```

---

## 3. CLI, Konfigurasi, & Exit Code Contract

### 3.1 Daftar Perintah CLI

* `agent run --prompt "<text>" [--mode safe|trusted|yolo] [--max-turns N] [--json]`
* `agent resume <session_id> [--approve-pending]`
* `agent replay <session_id> --mode mock|live [--verify-hash]`
* `agent sessions list | inspect <session_id> | prune [--older-than 30d]`
* `agent config init | validate | show`
* `agent mcp list | add <name> | test <name> | remove <name>`

### 3.2 Precedence Konfigurasi

Dari prioritas tertinggi ke terendah:

1. CLI Flags (`--timeout`, `--mode`, `--provider`)
2. Environment Variables (`AGENT_API_KEY`, `AGENT_LOG_LEVEL`, `AGENT_OTLP_ENDPOINT`)
3. File konfigurasi repo (`.agent/config.toml`)
4. File konfigurasi global (`~/.config/agent/config.toml` atau `%APPDATA%\agent\config.toml`)
5. Default internal

### 3.3 Penyimpanan API Key

API key **tidak pernah** ditulis ke `.agent/config.toml`, SQLite, log, atau *trace*. Kredensial dibaca dari environment variable atau OS keyring/secret store.

### 3.4 Tabel Exit Code

| Code | Makna |
| --- | --- |
| `0` | Sesi selesai sukses (`completed`) |
| `1` | Kesalahan fatal sistem / internal error |
| `2` | Argumen CLI atau konfigurasi tidak valid |
| `3` | Dibatalkan oleh pengguna (`SIGINT`/`SIGTERM`) setelah *graceful checkpoint* |
| `4` | Batas `max_turns`, `timeout`, atau `cost_budget` tercapai |
| `5` | Pelanggaran keamanan / *approval* ditolak oleh pengguna |
| `6` | Validasi hash gagal saat `agent replay --verify-hash` |

---

## 4. Security & Trust Model

### 4.1 Workspace Jail & Path Traversal Protection

* Setiap operasi file wajib melakukan **canonical path resolution** (`std::fs::canonicalize`) dan memverifikasi bahwa target berada di dalam `repo_root`.
* *Symlink* yang mengarah ke luar `repo_root` otomatis ditolak dengan error kelas keamanan (exit/tool error `PATH_OUTSIDE_WORKSPACE`).

### 4.2 Approval Modes

| Mode | Perilaku Eksekusi Tool |
| --- | --- |
| **`safe` (default)** | `read_file`, `list_dir`, `search_code` berjalan otomatis. `apply_patch` dan `run_command` wajib konfirmasi interaktif pengguna (atau *flag* `--approve-pending` saat *resume*). |
| **`trusted`** | `apply_patch` di dalam `repo_root` berjalan otomatis. `run_command` berjalan otomatis hanya jika cocok dengan *allowlist* di config; perintah di luar *allowlist* tetap meminta konfirmasi. |
| **`yolo`** | Semua tool berjalan tanpa konfirmasi (hanya direkomendasikan di dalam *container*/VM terisolasi). |

### 4.3 Keamanan MCP Server Eksternal

* Hanya server MCP yang terdaftar di *allowlist* konfigurasi yang boleh dijalankan.
* Komunikasi `stdio` dijalankan sebagai *child process* terisolasi dengan *environment sanitization* (hanya meneruskan env yang eksplisit diizinkan).
* Setiap panggilan MCP dibatasi `timeout` dan proses *child* dihentikan (*kill process group*) saat *timeout* atau *cancel* agar tidak meninggalkan *orphan process*.

### 4.4 Redaksi Secret & Audit Log

* Sebelum menulis ke *event log*, *trace*, stdout log, maupun OTLP span, seluruh string melewati **Secret Redactor** berbasis pola (API key, Bearer token, AWS key, nilai env yang ditandai sensitif) dan diganti menjadi `[REDACTED]`.
* Setiap eksekusi `apply_patch` dan `run_command` dicatat dalam *audit event* khusus (`tool.mutating_executed`) lengkap dengan *actor/mode*, argumen teredaksi, dan *status*.

---

## 5. Model Routing & Inference Policy

| Kebijakan | Spesifikasi |
| --- | --- |
| **Provider Adapters** | Trait `LlmProvider` dengan adapter terpisah untuk **OpenAI-compatible** dan **Anthropic-compatible** guna menangani perbedaan format *streaming chunk*, *tool_use*, dan *structured output*. |
| **Fallback Trigger** | Fallback ke `secondary` provider dipicu hanya pada: HTTP `429` (setelah *retry* habis), `5xx`, *connection timeout*, atau *stream reset*. Kesalahan validasi skema JSON (`400`) **tidak** memicu fallback provider. |
| **Retry & Backoff** | *Exponential backoff* dengan *jitter*: base `500ms`, multiplier `2.0`, max `3` percobaan per *request*. |
| **Timeout & Budget** | `request_timeout_ms` default `60_000ms` (stream idle timeout `15_000ms`). Mendukung `max_input_tokens`, `max_output_tokens`, dan `max_cost_usd` per sesi. |
| **Streaming + Schema** | Token teks di-*stream* langsung ke terminal. Fragmen argumen *tool call* diakumulasi dalam *buffer*, divalidasi penuh terhadap JSON Schema **sebelum** tool dieksekusi. Jika invalid, *tool* tidak dieksekusi dan pesan error validasi dikirim balik ke LLM (maks. `2` kali perbaikan per *turn*). |
| **Pengukuran TTFT** | Dipecah menjadi dua metrik: **`ttft_provider_ms`** (kirim HTTP request hingga *first byte/chunk* diterima) dan **`ttft_local_overhead_ms`** (rakit konteks + *serialize* + *render* terminal). Target v1.0: **p95 `ttft_local_overhead_ms` ≤ 50ms**. |

---

## 6. Tooling, Protokol, dan Eksekusi

### 6.1 Built-in Tools (`AgentTool` Trait)

1. **`read_file`**: Membaca teks dengan dukungan rentang baris dan batas ukuran maksimum.
2. **`list_dir`**: Mendaftar isi direktori di dalam `repo_root` (menghormati `.gitignore`).
3. **`search_code`**: Pencarian teks/regex cepat di dalam `repo_root` dengan batas jumlah hasil.
4. **`apply_patch` (Transaksional Multi-File):**
* Menerima format *unified diff*.
* **Transaction/Journal:** Seluruh file target di-*stage* di direktori sementara internal `.agent/staging/<tx_id>/`, divalidasi (hash, encoding UTF-8, newline consistency, penolakan file *binary* & file melebihi batas ukuran), lalu di-*commit* secara berurutan dengan *backup* di memori/journal. Jika satu file gagal di-*commit*, seluruh file pada transaksi tersebut di-*rollback*.


5. **`run_command` (Verifikasi Build/Test/Lint):**
* Working directory dikunci ke `repo_root`.
* *Environment sanitization*: menghapus secret/API key harness dari *child process env*.
* *Allowlist/Denylist* command berdasarkan *approval mode*.
* *Timeout* default `120` detik per command.
* *Output truncation*: memotong `stdout`/`stderr` di batas default `32 KB` (kepala + ekor) agar *context window* tidak meluap.
* Pada *cancel*/timeout, mengirim `SIGTERM` lalu `SIGKILL` ke seluruh **process group** (POSIX) atau *Job Object* (Windows).
* Mengembalikan payload terstruktur: `{ exit_code, stdout, stderr, truncated, duration_ms, timed_out }`.



### 6.2 Kelas Error Tool

* **Recoverable Error** (misalnya file tidak ditemukan, *patch conflict*, test gagal/exit code ≠ 0) → dikembalikan ke LLM sebagai payload terstruktur agar agen dapat memperbaiki langkahnya.
* **Fatal / Security Error** (*workspace escape*, *auth failure*, *DB lock*, *cancellation*) → menghentikan *loop* secara aman dan menulis *checkpoint*.

---

## 7. State Machine, Event Sourcing, & Resume Semantics

### 7.1 Transisi State Formal

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Planning: user prompt / resume
    Planning --> LlmStreaming: request sent
    LlmStreaming --> ToolValidating: tool_call received
    LlmStreaming --> Checkpointing: final answer
    ToolValidating --> LlmStreaming: schema invalid (retry <= 2)
    ToolValidating --> ToolRunning: schema valid & approved
    ToolRunning --> Checkpointing: tool result recorded
    Checkpointing --> Planning: more turns needed
    Checkpointing --> Completed: final answer persisted
    LlmStreaming --> Cancelled: cancel signal
    ToolRunning --> Cancelled: cancel signal (after grace period)
    Planning --> Failed: fatal error / budget exceeded
    ToolValidating --> Failed: security violation
    ToolRunning --> Failed: fatal tool error

```

### 7.2 Event Sourcing & Checkpoint (SQLite WAL)

* **Event Log adalah *source of truth*:** Tabel `events` bersifat *append-only* dengan kolom `(seq_id INTEGER PRIMARY KEY AUTOINCREMENT, session_id, turn_id, event_type, payload_json, created_at)`.
* **Format Checkpoint:** Tabel `checkpoints` menyimpan `schema_version`, `session_id`, `last_event_seq`, `state_name`, dan *snapshot* ringkas konteks aktif.
* **Idempotency & Crash Mid-Tool:**
* Setiap *tool call* diberi `tool_call_id` unik dan *event* status (`tool.started` → `tool.completed` / `tool.failed`).
* Jika *crash* terjadi **sebelum** `tool.completed`, saat `agent resume`:
* Tool **idempoten/read-only** (`read_file`, `search_code`, `list_dir`) boleh dijalankan ulang.
* Tool **mutating** (`apply_patch`, `run_command`) ditandai `ambiguous_after_crash` dan **tidak dijalankan ulang otomatis** tanpa konfirmasi pengguna (mencegah duplikasi efek samping).


* Tool yang sudah memiliki event `tool.completed` di SQLite **tidak pernah** dieksekusi ulang.



---

## 8. Replay Contract

* Data yang direkam pada setiap *turn*: *rendered prompt*, parameter model, respons mentah LLM (teredaksi), `tool_call_id`, argumen *tool*, output/error *tool*, hasil validasi skema, dan **SHA-256 hash** dari output *tool*.
* **`--mode mock` (Default):**
* **Zero network, zero repo mutation.**
* Mengambil respons LLM dan output *tool* langsung dari trace SQLite.
* Memvalidasi SHA-256 hash output dan menormalkan *timestamp* agar urutan *turn* 100% deterministik.


* **`--mode live`:**
* Menampilkan peringatan eksplisit bahwa efek samping ke repositori atau jaringan dapat terjadi.
* Memanggil ulang LLM dan/atau *tool* nyata sesuai konfigurasi, lalu membandingkan *diff* hasil terhadap *trace* asli.



---

## 9. Strategi Memori & Isolasi

| Lapisan | Implementasi | Isolasi & TTL |
| --- | --- | --- |
| **Working Context** | Riwayat aktif *turn* berjalan, *diff* terbaru, dan potongan file yang sedang diedit. | Per `session_id`; otomatis diringkas saat mencapai ambang batas *token budget*. |
| **Episodic Memory** | Ringkasan keputusan arsitektur dan error yang sudah teratasi di SQLite. | Di-index per `repo_hash` (SHA-256 dari canonical path `repo_root` + remote URL jika ada). TTL default **30 hari**, dibersihkan otomatis saat `agent sessions prune` atau startup. |
| **Semantic Retrieval** *(Target v1.1)* | Embedding via provider disimpan di tabel SQLite `semantic_chunks`, *chunking* per AST/fungsi, trigger saat file berubah. | Terisolasi per `workspace_id`; TTL default **14 hari**. Ditunda ke v1.1 agar MVP v1.0 fokus dan ringan. |

---

## 10. Observability, Privasi, & Graceful Cancel

### 10.1 Telemetri & Retensi

* **Structured Logging:** `tracing` + `tracing-subscriber` (JSON) memuat `trace_id`, `session_id`, `turn_id`, dan `tool_name`. Default disimpan lokal dengan rotasi file dan retensi **14 hari**.
* **Sampling & Fallback OTLP:** Default `sampling_rate = 1.0` untuk mode CLI lokal (dapat diubah di config). Jika OTLP collector tidak tersedia, exporter melakukan *non-blocking drop/fallback* ke log JSON lokal tanpa menggagalkan eksekusi agen.
* **Privasi:** Seluruh log dan span wajib melewati **Secret Redactor** sebelum dikirim/ditulis.

### 10.2 Graceful Cancellation

* `tokio_util::sync::CancellationToken` dihubungkan ke `SIGINT` (`Ctrl+C`) dan `SIGTERM`.
* Alur saat *cancel* diterima:
1. Memutus *stream* token dari provider LLM.
2. Memberikan *grace period* default **5 detik** bagi `apply_patch` untuk menyelesaikan *commit/rollback* atau `run_command` untuk mematikan *process group*.
3. Menulis *event* `session.cancelled` dan *checkpoint* terakhir ke SQLite sebelum keluar dengan exit code `3`.



---

## 11. Acceptance Criteria (Testable / Given-When-Then)

1. **Code Editing End-to-End:**
*Given* repositori Rust lokal dengan unit test yang gagal, *when* pengguna menjalankan `agent run --prompt "perbaiki test gagal"`, *then* agen memanggil `read_file`/`search_code`, menerapkan perubahan via `apply_patch`, menjalankan `run_command` (`cargo test`), dan berakhir dengan exit code `0` serta `cargo test` lulus.
2. **Schema Validation Gate:**
*Given* respons LLM berisi argumen JSON yang tidak sesuai skema tool, *when* harness memasuki state `ToolValidating`, *then* tool **tidak dieksekusi**, error validasi dikirim balik ke LLM, dan proses gagal terkontrol jika retry melebihi batas `2`.
3. **Crash Recovery & Idempotency:**
*Given* sesi dihentikan paksa (`SIGKILL`) tepat setelah satu *tool call* selesai (`tool.completed`) dan satu *mutating tool* sedang berjalan (`tool.started`), *when* `agent resume <session_id>` dijalankan, *then* tool yang sudah `completed` **tidak dieksekusi ulang** dan *mutating tool* yang terputus meminta konfirmasi pengguna.
4. **Offline Replay Determinism:**
*Given* sesi yang sudah selesai, *when* `agent replay <session_id> --mode mock --verify-hash` dijalankan tanpa koneksi internet, *then* seluruh urutan *turn* terekonstruksi identik, hash cocok (exit code `0`), dan `git status` repositori tidak berubah.
5. **Memory Isolation & TTL:**
*Given* dua repositori berbeda (`repo_a`, `repo_b`) dan satu entri *episodic memory* yang telah melewati TTL, *when* pencarian memori dijalankan di `repo_b`, *then* data dari `repo_a` maupun entri kedaluwarsa tidak dikembalikan.
6. **Security & Path Traversal:**
*Given* prompt atau tool call yang mencoba membaca `../../etc/passwd` atau symlink ke luar `repo_root`, *when* divalidasi oleh `Security Guard`, *then* akses ditolak dan dicatat sebagai pelanggaran keamanan.
7. **Graceful Cancel:**
*Given* `run_command` sedang berjalan lama, *when* pengguna menekan `Ctrl+C`, *then* proses anak (*process group*) dihentikan dalam ≤ 5 detik, SQLite lolos `PRAGMA integrity_check`, tidak ada file korup, dan CLI keluar dengan exit code `3`.

---

## 12. Test & Verification Plan

| Lapisan Pengujian | Cakupan |
| --- | --- |
| **Unit Tests** | Path canonicalization, Secret Redactor, transaksional `apply_patch` (termasuk simulasi gagal commit & rollback), output truncation, dan validator JSON Schema. |
| **Integration Tests (SQLite & Replay)** | Persistensi *event sourcing*, *checkpoint cursor*, `agent resume`, serta `agent replay --mode mock --verify-hash` pada *in-memory/temp* SQLite. |
| **Mock MCP Server** | Server MCP `stdio` buatan untuk menguji *discovery*, *timeout*, *kill orphan process*, dan *environment sanitization*. |
| **Crash & Cancel Injection** | Simulasi `SIGKILL` di tengah *tool call* serta `SIGINT` saat `run_command` aktif, diverifikasi dengan `PRAGMA integrity_check` dan `git diff`. |
| **Schema Fuzz / Negative Tests** | Pengujian input JSON malformat, field hilang, tipe salah, dan *nested payload* ekstrem pada parser `AgentTool`. |
| **Cross-Platform Matrix** | CI pipeline untuk Linux (`ubuntu-latest`), macOS, dan Windows 11 (PowerShell + WSL2 Ubuntu). |