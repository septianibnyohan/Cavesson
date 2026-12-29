# Plan: Interactive Input Loop (`agent chat`) — ala Claude Code / Goose / Antigravity

Status: **Diimplementasikan (M1–M4)** — 2026-12-30
Tanggal rencana: 2026-12-30

Catatan implementasi:

- `src/chat.rs` (`agent chat`), `Agent::continue_episode`/`open_chat_session`/`close_chat_session`/
  `force_compact`, `CancelHandle` per-episode, `sessions.kind` + status `awaiting_input`,
  `[interactive]` config, `rustyline` (Ctrl+J = newline, Enter = submit), `SessionApprover`
  (y/a/n), slash commands, `--continue`, `--json`.
- Test: `tests/chat_integration.rs` (12, termasuk PTY Ctrl+J dan SIGINT cancel episode) +
  unit `chat::tests`.
- Belum diimplementasikan (opsional): spinner animasi & render markdown (M5/TUI), `--verbose`
  diff viewer; `[interactive].ui/color/spinner` saat ini diterima & divalidasi tetapi output
  chat masih memakai renderer plain.

---

## 1. Tujuan & pengalaman target

Menambah mode **chat interaktif** berkelanjutan di terminal, sehingga pengguna bisa memberi
prompt berulang kali dalam satu sesi tanpa keluar-masuk CLI:

```
❯ perbaiki test yang gagal di src/patch.rs
● read_file(src/patch.rs) ✓
● run_command(cargo test) ✓  exit 0
… ringkasan jawaban (streaming) …

  ⏺ 3 turns · 12.4k in / 1.1k out · $0.004 · ses_ab12cd

❯ lanjut, tambahkan test edge case
   …
```

Referensi perilaku yang ditiru:

- **Claude Code**: prompt `❯`, output streaming, tool call ringkas `● tool(args) ✓`,
  slash command (`/help`, `/clear`, `/model`, `/cost`, `/resume`), Ctrl+C = cancel turn
  aktif (bukan keluar), Ctrl+C kedua = keluar.
- **Goose**: mode/approval terlihat di status, history & resume sesi, **Ctrl+J = newline**
  (Enter = kirim).
- **Antigravity**: approval eksplisit sebelum aksi mutating, tampilan perubahan (diff).

**Non-goal v1**: full-screen TUI (ratatui), autocomplete semantic, GUI/Web, voice,
multi-agent.

---

## 2. Keputusan desain utama

| # | Keputusan | Alasan |
|---|---|---|
| D1 | **Line-mode REPL dulu** (bukan full TUI), dengan abstraksi `LineEditor` agar bisa diganti `reedline`/`ratatui` nanti | Risiko rendah, kompatibel SSH/static-musl, bisa diuji lewat pipe |
| D2 | **1 sesi = 1 thread percakapan**, berisi banyak **episode** (1 prompt user → jawaban final/cancel/fail) | Sama seperti Claude Code; `/resume` dan `sessions inspect` tetap satu identitas |
| D3 | `turn_id` di DB **monoton lintas episode**; episode dilacak terpisah (`episode`, `turn_in_episode`) | Agar `replay`, event ordering, dan `llm_traces` tetap unik & deterministik |
| D4 | **Ctrl+C per-episode**: cancel token dibuat per episode, bukan per proses | Loop tetap hidup setelah cancel; perilaku one-shot (`force_exit`) dipertahankan |
| D5 | Approval lewat **channel → UI coordinator** (bukan `stdin().read_line()` di `InteractiveApprover`) | Editor memegang terminal; `InteractiveApprover` saat ini konflik dengan input owner |
| D6 | Output `agent run --prompt` / `--json` **tidak berubah** (byte-level) | 30 integration test yang ada bergantung pada output |
| D7 | Status sesi baru: `awaiting_input`; `completed` hanya saat `/exit` (chat) | Crash-resume & retensi tidak terganggu; `completed` tetap final untuk one-shot |
| D8 | **Enter = kirim, Ctrl+J = newline** (seperti Goose), terminal raw mode saat editor aktif | Multi-line input yang nyaman; lihat §5 |

---

## 3. Perubahan model sesi & state machine

### 3.1 New `RunKind` / entry point di `Agent`

Saat ini:

- `fresh()` → selalu `create_session` baru.
- `resume()` → menolak sesi `completed`, restore history dari checkpoint, reconcile
  in-flight tools.

Rencana:

- Tambah `Agent::continue_episode(session_id, prompt, cancel)` (atau perluas `RunOptions`
  dengan `kind: Continue`):
  1. Load sesi + checkpoint terakhir (history, `completed_tool_calls`, `episode`, `turn_seq`).
  2. Tolak bila `repo_hash` beda (sudah ada).
  3. Terima status `awaiting_input`; untuk sesi chat yang crash (`running`) → pakai jalur
     `reconcile_inflight_tools` yang sudah ada. Sesi `completed` one-shot → tolak (perilaku lama).
  4. Append `ChatMessage::user(prompt)` ke history, `episode += 1`, `turn_in_episode = 0`,
     `turn_seq` lanjut.
  5. `StateMachine::new()` (mulai dari `Idle`) untuk episode baru — `Completed/Cancelled/Failed`
     tetap terminal per episode, tidak perlu ubah transisi FSM.
  6. Status sesi → `running`, append event baru `chat.prompt` (payload: `episode`, `prompt_len`,
     `session_id`).
  7. Panggil `drive()` yang sudah ada, dengan `max_turns` **per episode**.
- `drive()` perlu tahu `turn_seq` global vs `turn_in_episode`:
  - `events.turn_id`, `llm_traces.turn_id`, `tool_calls.turn_id` → pakai `turn_seq` monoton.
  - Logika `final_turn = turn_in_episode >= max_turns` → pakai counter episode.
- `finish_*` dalam mode chat:
  - Sukses → checkpoint, tandai status `awaiting_input`, jangan `finalize_session`, jangan emit
    `session.completed`; emit `episode.completed` + update `final_answer` (kolom `COALESCE` sudah ada).
  - Cancelled/Failed → checkpoint, status `awaiting_input` (episode gagal bisa dilanjut prompt baru),
    event tetap tercatat.
  - `/exit` → `finalize_session(status="completed")` + emit `session.completed`.
- `session_prompt(sctx)` untuk retrieval memory: gunakan **prompt episode aktif** sebagai query
  `render_for_prompt`, bukan prompt pertama (prompt pertama tetap disimpan sebagai judul sesi).

### 3.2 Store (`src/store.rs`)

- Kolom baru di `sessions`: `kind TEXT NOT NULL DEFAULT 'oneshot'` (`oneshot|chat`). Migrasi
  idempoten (`schema_meta` / `PRAGMA table_info` guard) saat `Store::open`.
- Tidak perlu tabel episode baru: `episode` cukup disimpan di snapshot checkpoint (JSON) + payload
  event. Jika nanti butuh list episode (`/history`), bisa ditambah kolom `episode` di
  `events`/`llm_traces` (opsional fase 2).
- Nilai `status` baru: `awaiting_input`. Cek semua query/list yang memfilter `status`
  (`sessions list`, `prune` — sesi chat aktif jangan di-prune).
- `latest_checkpoint()` sudah ada; tambah helper `latest_checkpoint_any_status()` bila perlu.

### 3.3 Replay (`src/replay.rs`)

- Karena `turn_id` monoton, `replay_mock` tetap jalan; tambahkan pengelompokan tampilan per episode
  (dari event `chat.prompt`) dan field `episode` di `ReplayedTurn`.
- `replay_live` per trayek turn tetap sama.

---

## 4. REPL & Input Loop (modul baru `src/chat.rs`)

### 4.1 Alur loop (single coordinator task)

```
loop {
  render status bar (mode, model, session id)
  line = editor.readline(PROMPT)                  // blocking -> spawn_blocking
  if EOF / Ctrl+D pada input kosong -> /exit
  match line:
    "/perintah ..." -> slash handler (tidak memanggil LLM)
    kosong          -> ulangi
    teks            -> run_episode(teks)
}

run_episode(teks):
  cancel = CancellationToken::new()  (per-episode)
  spawn agent.continue_episode(...)
  loop select! {
     hasil agent        -> render footer (turns, token, cost), break
     approval_request   -> tampil chooser [y] sekali / [a] selalu tool ini / [n] tolak / [d] detail
     key event Ctrl+C/Esc -> cancel.cancel() (graceful; tidak keluar)
     key event Ctrl+C kedua -> exit(130)
  }
```

### 4.2 Editor & fitur input

- Crate: **`rustyline`** (fase 1, minimal) di balik trait `LineEditor`; opsi upgrade ke
  `reedline` bila butuh hints/menu completion.
- History: `~/.local/share/agent/history` (hormati `XDG_DATA_HOME`), permission `0600`, isi
  diredaksi `SecretRedactor` sebelum ditulis. Dimuat saat start, disimpan saat exit.
- Multiline: lihat §5 (Ctrl+J = newline, Enter = submit).
- Key binding minimal: Up/Down history (atau navigasi baris saat multi-baris), Ctrl+R search,
  Ctrl+U/Ctrl+W/Ctrl+L (clear screen), Ctrl+C (clear input saat idle; cancel saat streaming),
  Ctrl+D (EOF saat kosong).
- **Non-TTY / piped**: baca stdin baris-per-baris (tanpa editor), tiap baris = prompt; EOF = exit.
  Penting untuk integration test dan skrip.
- Saat agent streaming, editor di-suspend; key watcher (`crossterm::event`) hanya aktif selama
  episode (raw mode aman dihentikan sebelum prompt muncul lagi).

### 4.3 Slash commands (v1)

| Command | Fungsi | Fase |
|---|---|---|
| `/help`, `/?` | daftar perintah + shortcut | M2 |
| `/exit`, `/quit` | finalize sesi, simpan history, exit 0 | M2 |
| `/new`, `/clear` | sesi baru (id baru), konteks kosong | M2 |
| `/session` | info sesi aktif (id, mode, model, repo, status) | M2 |
| `/resume <id>` | pindah ke sesi chat lain (repo sama) | M2 |
| `/mode safe\|trusted\|yolo` | ganti approval mode runtime (update config in-memory) | M2 |
| `/model <name>`, `/provider <kind>` | ganti model/provider runtime (route ke `ModelRouter`) | M2 |
| `/cost` | total token in/out, cost, p95 TTFT sesi | M3 |
| `/context` | estimasi token, jumlah pesan, status kompaksi | M3 |
| `/compact` | paksa kompaksi `WorkingContext` sekarang | M3 |
| `/config`, `/mcp`, `/sessions`, `/replay <id>` | delegasi ke handler CLI yang sudah ada | M3 |
| `/export [file.md]` | ekspor transkrip (tanpa secret) | M4 |

Parser: satu fungsi `parse_slash(&str) -> Option<SlashCommand>`, unit-testable; prefix unik
(`/c` ambigu → tampilkan saran).

### 4.4 Approval di REPL

- `InteractiveApprover` tetap dipakai untuk `agent run` di TTY (kompatibel).
- Untuk chat: `ChannelApprover` — implementasi `Approver` yang mengirim `ApprovalRequest` via
  `mpsc` + menerima `ApprovalDecision` via `oneshot`. `ReplApprover` dipilih di `pick_approver`
  saat mode chat.
- Ekstensi `ApprovalDecision`: `Approved`, `Denied`, `ApprovedAlways` (in-memory allowlist per
  tool untuk sesi; `/mode` tidak berubah). Bila ingin persisten → tulis ke config lewat aksi
  eksplisit.
- Saat chooser tampil: timer/status tetap; Esc atau `n` = deny (exit code 5 di one-shot tetap;
  di chat cukup lanjut prompt).

### 4.5 Sinyal & cancellation

- `spawn_signal_handler(..., force_exit=true)` saat ini memanggil `std::process::exit` setelah
  grace. Untuk chat:
  - Satu SIGINT → cancel token episode aktif (graceful checkpoint, status `awaiting_input`),
    REPL lanjut.
  - SIGINT kedua dalam grace, atau SIGINT saat idle → `exit(130)` (atau exit 0 setelah finalize
    untuk `/exit`).
  - SIGTERM → graceful shutdown loop (finalize sesi chat → `awaiting_input`, simpan history,
    exit 143).
- Saat editor dalam raw mode, Ctrl+C datang sebagai key event (0x03) bukan sinyal → ditangani di
  key handler, bukan signal handler. Dua jalur ini harus disatukan lewat helper
  `CancelController`.

---

## 5. Multi-line Input: Ctrl+J = newline (seperti Goose)

### 5.1 Perilaku target

```
❯ buatkan fungsi ini:
  │ fn main() {
  │     println!("hi");
  │ }
[Enter ↓]
● read_file(src/main.rs) ✓
  ...
```

- **Enter** (`CR`/0x0D) → submit seluruh buffer (multi-baris) sebagai satu prompt ke agent.
- **Ctrl+J** (`LF`/0x0A) → sisipkan `\n` di posisi kursor, **tidak** submit; prompt turun ke
  baris kontinuasi `  │ `.
- Cursor bisa digerakkan di dalam buffer multi-baris (←/→/Home/End/Backspace/Delete/Ctrl+A/E/Ctrl+K/Ctrl+W).
- **Up/Down**: pindah baris di dalam buffer bila buffer multi-baris; history hanya saat kursor di
  baris pertama/terakhir (atau pakai Ctrl+P/Ctrl+N untuk history).
- **Paste** (`bracketed paste`): newline di dalam paste masuk sebagai newline literal, bukan
  submit (penting — tanpa ini, paste multi-baris akan terkirim per baris).
- Saat idle, **Ctrl+C** membersihkan buffer (buffer multi-baris dibuang seluruhnya); Ctrl+C saat
  buffer kosong → hint "tekan Ctrl+C lagi untuk keluar" / atau langsung exit (ikuti keputusan
  open question).
- **Ctrl+D** pada buffer kosong → EOF → finalize sesi & keluar (sama seperti `/exit`).
- Prompt kosong (hanya whitespace/newline) tidak dikirim; Enter pada buffer kosong → baris baru
  prompt biasa.

### 5.2 Syarat teknis yang harus dijaga

1. **Terminal wajib raw mode saat editor aktif**:
   - Enabled `ICRNL` (default cooked mode) membuat `LF` (0x0A) ditranslasikan jadi `CR` sehingga
     Ctrl+J tak bisa dibedakan dari Enter.
   - `rustyline`/`reedline` sudah menangani ini; pastikan **tidak** ada jalur fallback yang
     membaca `stdin().read_line()` mode cooked saat TTY (khusus non-TTY/pipe tetap line-per-line).
2. **Keybinding harus di-override eksplisit** (jangan andalkan default crate):
   - `rustyline`: `Enter` → `Cmd::AcceptLine`; `Ctrl+J` (`KeyEvent(Char('j'), CONTROL)` / byte
     0x0A) → `Cmd::Newline` (atau insert `\n`).
   - `reedline`: `Enter` → `Submit` (default); `(CONTROL, Char('j'))` / `KeyCode::Enter` +
     `KeyModifiers::CONTROL` → `EditCommand::InsertNewline`.
   - Abstraksi `LineEditor` di M2 harus mengekspos `Keymap::{Submit, Newline, ...}` agar bisa
     di-swap tanpa ubah `chat.rs`.
3. **Windows & terminal aneh**: di Windows Terminal/Linux Console, Ctrl+J umumnya terkirim
   sebagai LF; tetapi bila suatu terminal mengirim CR untuk keduanya, sediakan fallback:
   - `\` di akhir baris + Enter = newline (seperti shell), dan
   - `Alt+Enter` / `Shift+Enter` bila terminal mendukung keyboard protocol (kitty / CSI-u),
     opsional.
4. **Non-TTY / `--json` / piped stdin**: multi-line editor dinonaktifkan; stdin dibaca baris per
   baris, tiap baris = satu prompt (newline literal tidak bisa lewat pipe tanpa framing —
   dokumentasikan).
5. **Rendering**: baris kontinuasi dengan prefix `  │ ` (dim/abu), tidak ikut terkirim ke LLM
   (prefix hanya visual); status bar disembunyikan selama editing agar tidak "lompat".
6. **Tidak ada auto-submit**: `readline()` kembali hanya pada Enter; Ctrl+J tidak memicu
   validator/callback yang mengakhiri input.
7. **Hint**: tampilkan petunjuk singkat di status/footer: `Enter ⏎ kirim · Ctrl+J baris baru`.

---

## 6. UI / Rendering

Pisahkan `Ui` dari `agent.rs` (atau tambah varian) — abstraksi event agar plain/json **persis
seperti sekarang**:

- `enum UiMode { Plain, Json, Pretty }`; `Plain` dan `Json` mereproduksi output
  `Ui::terminal(json)` saat ini.
- Event internal (bukan `println!` langsung): `TurnStarted`, `AssistantDelta`, `AssistantDone`,
  `ToolCallStarted`, `ToolCallFinished`, `ApprovalRequested`, `Compaction`, `UsageUpdate`,
  `Warning`, `EpisodeDone`.
- `Pretty` renderer (modul `src/render.rs`):
  - Spinner (braille, `indicatif`/hand-rolled crossterm) saat menunggu token pertama
    (`ttft_provider_ms` sudah tersedia).
  - Tool call: `● read_file(src/patch.rs)  ✓ 132ms` / `✗`, argumen dipotong; `apply_patch` →
    ringkasan diff (`+12 -3`, daftar file; opsi `--verbose` untuk diff penuh).
  - Warna: hormati `NO_COLOR`, `TERM=dumb`, dan non-TTY → fallback plain otomatis.
  - Footer per episode: `turns · tokens in/out · cost · durasi · session id`.
  - Log `tracing` diarahkan ke file `.agent/logs/` (sudah ada); pastikan tidak ada yang menulis
    ke stdout di tengah prompt. Warning `eprintln!` → koordinat lewat renderer.

---

## 7. CLI & Config

### 7.1 `main.rs`

- Subcommand baru:

  ```
  agent chat [--session <id>] [--continue] [--mode ...] [--provider ...] [--model ...]
             [--max-turns N] [--json]
  ```

  - `--session` → lanjutkan sesi chat; `--continue`/`-c` → sesi chat terakhir di repo ini.
  - `--json` di chat → output JSONL event (untuk otomasi), tanpa editor interaktif.
- `agent run`, `resume`, `replay`, `sessions`, `config`, `mcp` **tidak berubah**.
- Opsional: `agent` tanpa subcommand → `chat` bila TTY (keputusan; default tetap clap help agar
  tidak breaking).

### 7.2 `config.rs`

Section baru `[interactive]` (dengan default, divalidasi seperti section lain):

```toml
[interactive]
ui = "pretty"                 # plain | pretty
color = "auto"                # auto | always | never
spinner = true
multiline = true
newline_key = "ctrl+j"        # ctrl+j | alt+enter | backslash-enter
history_size = 1000
history_file = ""             # kosong = default XDG (~/.local/share/agent/history)
show_usage_footer = true
```

Precedence sama: CLI → env → repo config → global config → default. Nilai `newline_key` yang tak
dikenal → exit 2.

---

## 8. Dependencies baru (`Cargo.toml`)

- `rustyline` (editor + history + custom keymap) — pure Rust, aman untuk static-musl.
- `crossterm` (key event watcher, raw mode, warna, cursor) — pure Rust.
- Opsional fase 3: `pulldown-cmark` (render markdown minimal) atau skip.
- Dev-dependency test PTY: `portable-pty` (atau `nix::pty`).
- Hindari crate yang butuh `libterm`, ncurses, atau OpenSSL → tetap sesuai target musl static.

---

## 9. Rencana pengujian

**Unit**

- `parse_slash`: semua perintah, alias, argumen hilang/asing.
- Episode merging: `turn_seq` monoton, `episode`/`turn_in_episode` reset benar.
- Renderer `Pretty` (snapshot text tanpa ANSI / dengan `NO_COLOR`) & `Plain` byte-identical
  dengan output lama.
- History: persist/load, redaksi secret.
- Keymap editor: `Enter → Submit`, `Ctrl+J → Newline`; buffer multi-baris + Up/Down; paste
  multi-baris tidak submit.

**Integration (`tests/chat_integration.rs`, binary asli via pipe non-TTY + PTY)**

1. `chat_two_prompts_keeps_history`: mock script 2 episode — assert trace request episode ke-2
   memuat history episode ke-1 (cek tabel `llm_traces`), session id sama,
   `sessions.status = awaiting_input` setelah tiap episode, `completed` setelah EOF/`/exit`.
2. `chat_slash_commands`: `/mode`, `/session`, `/new`, `/help` tanpa memanggil provider (assert
   tidak ada trace baru).
3. `chat_sigint_cancels_episode_not_process` (Unix, `kill -INT`): episode jadi cancelled, proses
   masih hidup & menerima prompt berikutnya; SIGINT kedua → exit 130.
4. `chat_crash_resume_still_reconciles`: matikan proses saat tool in-flight, `agent chat
   --session` atau `agent resume` merekonsiliasi.
5. `chat_approval_always_allow`: tool butuh approve → `y` lalu `a` → tool kedua tidak ditanya lagi.
6. `replay_chat_session`: `replay --mode mock --verify-hash` untuk sesi multi-episode.
7. `agent_run_output_unchanged`: regresi output one-shot (test yang sudah ada tetap hijau).
8. **PTY: `ctrl_j_inserts_newline_enter_submits`**: kirim `"baris1"` + `0x0A` + `"baris2"` +
   `0x0D`; assert `llm_traces` request berisi satu user message `"baris1\nbaris2"`. Test kedua:
   bracketed paste multi-baris tidak memecah jadi banyak prompt.

**Manual QA checklist**: resize terminal, paste multi-baris, Ctrl+J/Enter, Ctrl+C saat
approval/spinner/input kosong, Ctrl+D, `NO_COLOR`, piped stdin, tmux/screen, GNOME Terminal,
kitty, VS Code terminal, static-musl binary di Ubuntu 22.04.

---

## 10. Milestones

| Milestone | Isi | Perubahan utama | Estimasi |
|---|---|---|---|
| **M1 — Core episode** | `continue_episode`, migrasi `sessions.kind`, status `awaiting_input`, `turn_seq`/`episode`, replay grouping | `agent.rs`, `store.rs`, `replay.rs` + unit test | ~1–1.5 hari |
| **M2 — REPL dasar** | `agent chat` (TTY & pipe), editor+history+multiline (**Ctrl+J/Enter**), slash command v1, cancel per-episode, `ChannelApprover` | `chat.rs` baru, `main.rs`, `config.rs`, deps | ~2 hari |
| **M3 — UX lengkap** | Pretty renderer (spinner, tool line, diff, footer), `/cost`, `/context`, `/compact`, `--json` chat, `NO_COLOR` | `render.rs` baru, `agent.rs` Ui event | ~2 hari |
| **M4 — Polish & rilis** | `/export`, `--continue`, integration + PTY test penuh, README, update `build-release.sh` smoke test chat, release notes | tests, docs | ~1–1.5 hari |
| **M5 — Opsional** | Full-screen TUI ratatui / mode plan / session picker / `/undo` patch | terpisah | — |

Total realistis: **~6–7 hari kerja** sampai M4.

---

## 11. Risiko & mitigasi

| Risiko | Mitigasi |
|---|---|
| Konflik input editor vs agent vs signal (raw mode) | Satu coordinator, key watcher hanya aktif saat episode, editor suspend saat streaming; Ctrl+C dua jalur disatukan |
| Ctrl+J tidak bisa dibedakan dari Enter di terminal yang salah | Raw mode wajib; fallback `\`+Enter / Alt+Enter; `newline_key` configurable |
| Output test one-shot berubah | `UiMode::Plain` dipertahankan byte-identical; test output lama jadi guard |
| `replay`/hash rusak karena `turn_id` reset | `turn_seq` monoton global; episode di payload event |
| Sesi chat tak sengaja ter-`prune`/dianggap selesai | Status `awaiting_input` + filter di `prune`, `list`; `completed` hanya saat finalize |
| Terminal sempit / ANSI di ssh | Fallback plain saat non-TTY/`TERM=dumb`, `NO_COLOR` |
| Static-musl build rusak oleh crate baru | Semua crate pure Rust tanpa native lib; smoke test `build-release.sh` |
| Crash di tengah episode multi-prompt | Checkpoint per turn sudah ada; resume pakai `reconcile_inflight_tools`; migrasi skema idempoten |

---

## 12. Pertanyaan terbuka (butuh keputusan)

1. **Line REPL** (rekomendasi) vs langsung full-screen TUI ratatui?
2. `agent` tanpa subcommand → langsung `chat` (seperti Goose) atau tetap print help?
3. `max_turns`: per prompt/episode (rekomendasi) atau per sesi?
4. `approved always` untuk tool: hanya in-memory per sesi (rekomendasi) atau persist ke config?
5. History file: global `~/.local/share/agent/history` (rekomendasi) atau per-repo `.agent/history`?
6. Perlu `/undo` (rollback `apply_patch` terakhir) di v1 atau roadmap?
