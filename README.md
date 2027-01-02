# cavesson

<p align="center">
  <a href="https://github.com/septianibnyohan/Cavesson/actions/workflows/ci.yml"><img src="https://github.com/septianibnyohan/Cavesson/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status (main)"></a>
  <a href="https://github.com/septianibnyohan/Cavesson/releases/latest"><img src="https://img.shields.io/github/v/release/septianibnyohan/Cavesson" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
</p>

<p align="center">
  <img src="assets/demo/cavesson-demo.gif" width="760"
       alt="cavesson chat demo: prompt -> read_file -> apply_patch -> final answer">
</p>

<p align="center"><sub>
Recorded from the real binary with the offline <code>mock</code> provider —
<code>python3 scripts/record-demo.py</code> · <a href="assets/demo/cavesson-demo.png">poster PNG</a> ·
<a href="assets/demo/cavesson-tui.png">TUI screenshot</a> · <a href="README.id.md">Bahasa Indonesia</a>
</sub></p>

**Cavesson** is a **Rust AI coding agent harness (CLI)**: an orchestration layer that lets an
LLM edit code in your local repository. It ships as one small static binary with an
OpenAI-/Anthropic-compatible client, built-in tools + MCP, a formal state machine, a SQLite
event log, crash recovery, deterministic offline replay, per-repo memory, and a security guard
(workspace jail, approvals, secret redaction).

Specs: [`docs/PRD.md`](docs/PRD.md) (v1.x contract) · [`docs/PRD-2.0.md`](docs/PRD-2.0.md) ·
[`docs/ui-ux.md`](docs/ui-ux.md) · [docs/](docs/)

## Features

- **Safe by default** — every path is canonicalised and jailed to the repo (symlink escapes
  blocked); mutating tools ask for approval (`safe` / `trusted` / `yolo`); secrets (API keys,
  Bearer tokens, JWTs, env values) are redacted from logs, traces and history.
- **Deterministic replay** — `cavesson replay <id> --mode mock --verify-hash` rebuilds a
  session with zero network and zero repo mutation, and fails (exit 6) on a tampered trace.
- **Crash recovery** — append-only event log + checkpoints; completed tool calls are never
  re-run, interrupted read-only tools are retried, interrupted mutating tools are flagged
  `ambiguous_after_crash` and need an explicit `--approve-pending`.
- **Transactional `apply_patch`** — multi-file unified diffs staged, validated (jail, UTF-8,
  binary, CRLF, hunk context) and committed atomically; one failed commit rolls every file back.
- **Provisioned LLM routing** — OpenAI-compatible (incl. DeepSeek, OpenRouter, Groq, Gemini)
  and Anthropic-compatible adapters with SSE streaming, retry with exponential backoff +
  jitter, fallback only for 429/5xx/timeout/reset, and token/cost budgets.
- **Context budget & compaction** — budget derived from `provider.context_window`; compaction
  keeps a token-sized tail, tool digests and the task, preserving `assistant(tool_calls) ↔ tool`.
- **Tools** — `read_file`, `list_dir`, `search_code` (gitignore-aware), `apply_patch`,
  `run_command` (process-group kill), plus MCP stdio servers namespaced `mcp__<server>__<tool>`.
- **Three front-ends, one engine** — line CLI (`cavesson chat`), full-screen TUI (ratatui) and
  desktop GUI (FLTK) share `src/engine.rs`, so a session can be resumed from any of them.

## Quick start

```bash
cargo build --release               # -> target/release/cavesson

cd /path/to/your/repo
cavesson config                     # interactive [provider] wizard: kind, base_url, model, api_key
# the key goes to ~/.config/cavesson/env (chmod 600), never into the config file

cavesson run --prompt "fix the failing test" --mode safe
cavesson chat                       # interactive loop: Enter sends, Ctrl+J newline
cavesson sessions list                  # inspect <id> | prune --older-than 30d
cavesson resume <session_id> --approve-pending
cavesson replay <session_id> --mode mock --verify-hash
cavesson mcp add rust-analyzer --command rust-analyzer
cavesson mcp test rust-analyzer
```

No API key needed for tests and demos — use the offline `mock` provider:

```bash
AGENT_MOCK_SCRIPT='[{"text":"reading","tool_calls":[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]},{"text":"done"}]' \
  cavesson run --prompt "look at Cargo.toml" --provider mock --mode yolo
```

Config precedence: **CLI flags → env** (`AGENT_MODE`, `AGENT_PROVIDER`, `AGENT_MODEL`,
`AGENT_BASE_URL`, `AGENT_MAX_TURNS`, `AGENT_TIMEOUT_MS`, `AGENT_LOG_LEVEL`,
`AGENT_OTLP_ENDPOINT`, `AGENT_API_KEY`) **→ `.agent/config.toml` (repo) →
`~/.cavesson/config.toml` (global) → built-in defaults**. An `api_key` written into a config file
is rejected (exit 2); config only names the env var (`provider.api_key_env`). `cavesson config`
accepts `openai`, `anthropic`, `deepseek`, `openrouter`, `groq`, `gemini` or `mock`.

### CLI commands

| Command | Purpose |
| --- | --- |
| `cavesson run --prompt "<text>" [--mode safe\|trusted\|yolo] [--max-turns N] [--json] [--provider K] [--model M] [--session ID] [--approve-pending]` | One-shot episode |
| `cavesson chat [--session ID] [--continue] [--json] [--mode ...] [--max-turns N]` | Interactive multi-episode loop; `--json` = JSONL, one prompt per stdin line |
| `cavesson resume <session_id> [--approve-pending] [--json]` | Continue from the last checkpoint |
| `cavesson replay <session_id> --mode mock\|live [--verify-hash] [--json]` | Rebuild the session; `--verify-hash` checks the trace SHA-256 (exit 6 on mismatch) |
| `cavesson sessions list \| inspect <id> \| prune [--older-than 30d]` | Session management |
| `cavesson config \| config init [--repo] \| validate \| show` | Wizard / template / validation |
| `cavesson mcp list \| add <name> --command C [--arg A] \| test <name> \| remove <name>` | MCP stdio allowlist |
| `cavesson tui [PATH] [--session ID] [--continue] [--mode ...]` | Launch the TUI (if `cavesson-tui` sits next to the binary) |

Chat slash commands: `/help`, `/exit`, `/new`, `/session`, `/sessions`, `/resume <id>`,
`/mode [safe|trusted|yolo]`, `/model [name]`, `/cost`, `/context`, `/compact`, `/config`,
`/mcp`, `/replay <id>`, `/export [path]`.

### Approval modes

| Mode | `read_file` / `list_dir` / `search_code` | `apply_patch` | `run_command` | `mcp__*` |
| --- | --- | --- | --- | --- |
| `safe` | allow | prompt | prompt | prompt |
| `trusted` | allow | allow | allow only commands on the config allowlist, else prompt | prompt |
| `yolo` | allow | allow | allow | allow |

In a prompt: `y` once, `a` always for this session, `n` deny (exit 5 for the episode; the chat
REPL stays alive).

### Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Session finished successfully |
| `1` | Fatal / internal error |
| `2` | Invalid CLI argument or configuration |
| `3` | Cancelled (SIGINT/SIGTERM) after a graceful checkpoint |
| `4` | `max_turns`, `timeout` or `cost_budget` reached |
| `5` | Security violation or approval denied |
| `6` | `--verify-hash` mismatch during replay |

## Interfaces

All three share `src/engine.rs` (`ChatOptions`, slash commands, episodes, approvals, SQLite
storage), so a session started in one can be continued in another with `--session <id>`.

| Interface | Folder | Run | Notes |
| --- | --- | --- | --- |
| CLI loop | `src/chat.rs` | `cavesson chat` | line REPL; pipes and `--json`; rustyline editor, Ctrl+J newline, history |
| TUI | `tui/` | `cavesson tui` or `cavesson-tui` | full-screen ratatui: scrollback, approval dialog, `Tab` completion |
| GUI | `gui/` | `cd gui && cargo run --release -- [PATH] [--mode yolo]` | FLTK (X11), session sidebar, approval dialog |

`tui/` and `gui/` are separate crates (own workspace) so the `cavesson` binary stays small and
ratatui / FLTK / X11-free.

![cavesson tui — full-screen UI with the approval dialog open](assets/demo/cavesson-tui.png)

The approval dialog appears when `safe`/`trusted` needs confirmation of a mutating tool
(`y` once · `a` always this session · `n` deny). The picture comes from ratatui's real
`TestBackend` buffer (`tui/examples/screenshot.rs`), so it is exactly what the TUI draws.

```bash
cargo build --release                                   # target/release/cavesson
cargo build --release --manifest-path tui/Cargo.toml    # tui/target/release/cavesson-tui
cp tui/target/release/cavesson-tui target/release/      # optional: so `cavesson tui` finds it
```

TUI keys: `Enter` send · `Ctrl+J` or `Alt+Enter` newline · `Esc`/`Ctrl+C` cancel turn ·
`PgUp`/`PgDn`/mouse scroll · `Tab` complete `/command` · `Ctrl+D` quit · approvals `y` / `a` / `n`.

GUI build prerequisites (Linux) and the packaging scripts are listed in
[`README.id.md`](README.id.md#antarmuka-cli-loop-tui-dan-gui) and `scripts/build-gui.sh`.

## Testing

```bash
cargo test                      # 82 unit + 1 bin + 52 integration tests
cargo test --manifest-path tui/Cargo.toml
cargo clippy --all-targets
```

CI (`.github/workflows/ci.yml`) runs `fmt` + `clippy -D warnings` + the test suites on
every push to `main` and every PR; `release.yml` calls the same workflow on a tag, so
`publish` cannot run from a red commit.

Integration tests map PRD §11 acceptance criteria: code editing end-to-end, JSON-Schema
validation gate, crash recovery & idempotency, deterministic replay + tampered-trace exit 6,
memory isolation/TTL, path traversal & symlink escape, graceful SIGINT (exit 3, clean DB) and
MCP env sanitisation.

## Project layout

```
src/agent.rs      state machine, agent loop, approvals, checkpoint, resume, cancel
src/engine.rs     the one engine shared by CLI / TUI / GUI
src/chat.rs       `cavesson chat` CLI layer (editor, pipe, JSONL, signals)
src/llm.rs        provider trait, OpenAI/Anthropic adapters, MockProvider, ModelRouter
src/tools.rs      AgentTool trait, 5 built-in tools, run_command sandbox
src/patch.rs      unified-diff parser + transactional apply + rollback
src/security.rs   WorkspaceJail, approval matrix, SecretRedactor, sanitize_env
src/store.rs      SQLite WAL schema and queries;   src/memory.rs  context + episodic memory
src/mcp.rs        MCP stdio client;   src/replay.rs  replay;   src/observe.rs  tracing/OTLP
tui/  gui/        separate crates;    scripts/  release, packaging, demo recorder
tests/            cli / chat / engine integration tests
```

## Docs & releases

- [`docs/PRD.md`](docs/PRD.md) — v1.x contract · [`docs/PRD-2.0.md`](docs/PRD-2.0.md) · [`docs/ui-ux.md`](docs/ui-ux.md)
- [`docs/FSD.md`](docs/FSD.md) · [`docs/SDD.md`](docs/SDD.md) · [`docs/TRD.md`](docs/TRD.md)
- [`RELEASE_NOTES-1.6.1.md`](RELEASE_NOTES-1.6.1.md)
- [`docs/repo-metadata.md`](docs/repo-metadata.md) — GitHub About panel: description, topics, social preview
- Portable static build: `scripts/build-release.sh` (musl by default). The cross-platform
  release matrix (Ubuntu / Fedora / macOS / Windows) and packaging scripts are documented in
  [`README.id.md`](README.id.md#rilis-lintas-platform-ubuntu-pop_os-fedora-macos-windows)

## Limitations (v1.x)

- Semantic retrieval (embeddings, `semantic_chunks`) is deferred to v1.1 — the table exists.
- MCP is stdio only; HTTP/SSE + OAuth/mTLS are v1.1.
- OTLP uses a minimal non-blocking HTTP/JSON exporter; failures fall back to local logs.
- On Windows `run_command` uses PowerShell and cancels via `Child::kill` (no Job Objects yet);
  WSL2 Ubuntu is recommended.
- No web/remote UI: CLI, TUI and the FLTK desktop GUI only.

## License

MIT — see [`LICENSE`](LICENSE).

Dokumentasi lengkap berbahasa Indonesia: [`README.id.md`](README.id.md)
