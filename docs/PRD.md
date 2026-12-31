# Product Requirements Document (PRD): Cavesson — Rust AI Agent Harness (CLI)

**Version:** 1.6 · **Status:** Implemented (replaces `docs/product.md` v1.1, which was written in Indonesian)

**Target platform:** CLI (Linux, macOS, Windows via PowerShell & WSL2 Ubuntu)
**Language/runtime:** Rust (async with `tokio`)

Companion documents: `TRD.md` (numbered requirements), `FSD.md` (behavioral
specification), `SDD.md` (architecture). Section numbers are referenced from
code comments (`PRD §3`, `§7.1`, …) and must remain stable.

---

## 1. Purpose, Personas, Scope

### 1.1 Background & goals

Developers need a lightweight, fast, secure and deterministic CLI-based AI
agent harness for **code editing** in local repositories. The harness is the
orchestration layer between cloud LLM APIs, local/external tools (via MCP),
and local SQLite-backed state that supports crash recovery, offline replay
and full auditability.

### 1.2 Target persona

Software engineers / backend & fullstack developers who work in the terminal,
are comfortable with Git, and need a precise, safe, debuggable-offline code
editing agent.

### 1.3 Delivery phasing

| Phase | Scope |
|---|---|
| **v1.0 (MVP)** | CLI contract (`run`, `chat`, `tui`, `resume`, `replay`, `sessions`, `config`, `mcp`); built-in tools (`read_file`, `list_dir`, `search_code`, transactional `apply_patch`, sandboxed `run_command`); cloud LLM routing with JSON-schema validation, retry, fallback and budget caps; formal state machine + SQLite WAL (event sourcing, checkpoints, idempotency); offline replay (mock & live); working context + episodic memory (isolated per `repo_hash`, TTL); security/trust model, secret redaction, graceful cancellation, structured logging/OTLP. |
| **v1.1+** | Semantic retrieval (`semantic_chunks` + embedding provider); extended MCP integrations; trace-payload compression; TUI/GUI front-ends as separate crates consuming the library. |

### 1.4 Non-goals

- No bundled GUI/Web/Desktop UI in the core (front-ends are separate crates).
- No distributed multi-node execution or cross-machine state sync.
- No model fine-tuning or local model hosting.

---

## 2. High-Level Architecture

```mermaid
flowchart TD
    CLI["CLI (clap / Ctrl+C / --json)"] --> SM["Agent Loop & Formal State Machine"]
    SM --> Router["Model Router (provider adapters, retry, budget)"]
    SM --> Sec["Security Guard (workspace jail, approval, redaction)"]
    Sec --> ToolReg["Tool Registry (Rust trait + MCP clients)"]
    SM --> Mem["Memory Manager (working + episodic; semantic later)"]
    SM --> Store["SQLite WAL (event log, checkpoints, traces)"]
    SM --> Otel["Observability (JSON logs, metrics, OTLP)"]
    ToolReg --> FS["Local repo (transactional patch & run_command)"]
    ToolReg --> MCP["External MCP servers (stdio)"]
```

---

## 3. CLI, Configuration & Exit-Code Contract

### 3.1 Command list

- `cavesson run --prompt "<text>" [--session ID] [--mode safe|trusted|yolo] [--max-turns N] [--timeout S] [--provider K] [--model M] [--base-url U] [--approve-pending] [--json]`
- `cavesson chat [--session ID | --continue] [same overrides]` — interactive REPL with slash commands
- `cavesson tui [args…]` — hand off to the separate `cavesson-tui` binary
- `cavesson resume <session_id> [--approve-pending] [--json]`
- `cavesson replay <session_id> [--live] [--verify-hash] [--json]`
- `cavesson sessions list | inspect <session_id> | prune [--older-than D]`
- `cavesson config init [--force] [--repo|--global] | validate | show` (no subcommand → interactive wizard)
- `cavesson mcp list | add <name> --command CMD | remove <name> | test <name>`

### 3.2 Configuration precedence

CLI flags > environment variables > repo config (`.agent/config.toml`) >
global config > built-in defaults. Effective config is always displayed
redacted (`config show`).

### 3.3 API-key storage

API keys must never be stored in config files. Config only *names* the
environment variable (`api_key_env`); keys live in env vars or in a
chmod-600 env file loaded at startup. Existing environment always wins.

### 3.4 Exit-code table (stable scripting contract)

| Code | Meaning |
|---|---|
| 0 | success (`EXIT_OK`) |
| 1 | fatal/internal error (`EXIT_FATAL`) |
| 2 | usage error (`EXIT_USAGE`) |
| 3 | cancelled by user (`EXIT_CANCELLED`) |
| 4 | budget exceeded (`EXIT_BUDGET`) |
| 5 | security violation (`EXIT_SECURITY`) |
| 6 | replay hash mismatch (`EXIT_HASH_MISMATCH`) |

---

## 4. Security & Trust Model

### 4.1 Workspace jail & path-traversal protection

All filesystem access is canonicalized and confined to the repository root
(`WorkspaceJail`); symlink escapes outside the repo are rejected.

### 4.2 Approval modes

| Mode | Behavior |
|---|---|
| `safe` (default) | read tools auto; `apply_patch` & `run_command` require interactive confirmation |
| `trusted` | patches auto; commands auto only when matching the allowlist |
| `yolo` | everything auto (documented as isolated-container-only) |

Approval decisions (approve-once / always / deny) are persisted as events.

### 4.3 External MCP server security

Only explicitly allowlisted servers may connect. Clients use stdio
JSON-RPC (initialize → tools/list → tools/call), sanitize child-process
environments (`env_allowlist`), enforce timeouts with process-group kill,
and namespace tool names as `mcp__<server>__<tool>`.

### 4.4 Secret redaction & audit log

A central `SecretRedactor` scrubs API keys, Bearer tokens, AWS-style keys,
JWTs and assignment-shaped secrets from every persisted event, log line and
displayed payload. The event log is append-only and serves as the audit
trail.

---

## 5. Model Routing & Inference Policy

- Provider adapters: OpenAI-compatible and Anthropic-compatible (incl.
  custom `base_url`s), SSE streaming with tool-call fragment accumulation;
  plus an offline deterministic `mock` provider.
- `ModelRouter`: exponential-backoff retry with jitter (base 500 ms, ×2,
  max 3 attempts); fallback providers only on 429/5xx/timeout/connection/
  stream-reset errors (never on 400).
- Budget caps: `max_input_tokens`, `max_output_tokens`, `max_cost_usd`;
  exceeding them terminates the run with exit 4.
- TTFT measurement split into provider time vs. local overhead.

---

## 6. Tooling, Protocol & Execution

### 6.1 Built-in tools (`AgentTool` trait)

| Tool | Kind | Notes |
|---|---|---|
| `read_file` | read-only | bounded output |
| `list_dir` | read-only | |
| `search_code` | read-only | gitignore-aware |
| `apply_patch` | mutating | transactional, hash-checked, deterministic |
| `run_command` | privileged | sandboxed, timeout, process-group SIGTERM→SIGKILL |

Tool arguments are validated against JSON Schema before execution; outputs
are truncated head+tail at 32 KB.

### 6.2 Tool error classes

`Recoverable` (LLM may fix: missing file, patch conflict, failing tests) vs.
`Fatal`/security (loop stops immediately). Recoverable results are fed back
to the model as tool output.

---

## 7. State Machine, Event Sourcing & Resume Semantics

### 7.1 Formal state transitions (PRD §7)

```
Idle → Planning → LlmStreaming → ToolValidating → ToolRunning
                                     ↑                  │
          (more tool rounds) ────────┘                  ↓
                     Checkpointing → Planning | Completed
Sinks: Cancelled, Failed (reachable from active states).
```

Illegal transitions are rejected at runtime by `StateMachine::transition`.

### 7.2 Event sourcing & checkpoints (SQLite WAL)

Every step appends events and persists a checkpoint after each turn. On
resume, completed tool calls (idempotency journal) are not re-executed;
in-flight calls are reconciled and ambiguous post-crash effects are flagged
(`ambiguous_after_crash`). Read-only tools may be re-run automatically.

---

## 8. Replay Contract

- **Mock replay**: zero network, zero repo mutation; recomputes recorded
  tool results and verifies SHA-256 hashes with normalized timestamps;
  mismatch → exit 6.
- **Live replay**: explicit warning, re-runs against real providers and
  diffs results against the recorded trace.

---

## 9. Memory Strategy & Isolation

- **Working context**: per-session assembly with token-budget compaction.
- **Episodic memory**: repo-scoped (keyed by `repo_hash`) records of
  decisions/resolved errors with TTL (default 30 days), recalled by
  relevance.
- **Semantic chunks**: table reserved for future embedding-based retrieval.

---

## 10. Observability, Privacy & Graceful Cancellation

### 10.1 Telemetry & retention

Structured JSON tracing where every log writer redacts each line; log
retention 14 days; non-blocking OTLP exporter with drop-to-local-log
fallback. All UI activity flows through structured `UiEvent`s so any sink
(terminal, JSON lines, markdown, TUI, GUI) can render it.

### 10.2 Graceful cancellation

SIGINT/SIGTERM flip a shared `CancellationToken`; the run stops within a
5-second grace period, persists state, exits 3; a watchdog forces exit if
the grace period elapses; repeated signals escalate.

---

## 11. Acceptance Criteria (testable)

Mapped to integration tests in `tests/` (see FSD §8 and TRD AC-1…AC-7):

1. A `run` with the mock provider completes fully offline and produces a
   verifiable session bundle.
2. Kill-and-resume continues to a terminal state without duplicating
   completed tool calls.
3. In `safe` mode no mutating tool runs without an approval decision;
   denials are recorded and respected.
4. Mock replay with intact data exits 0; tampered data exits 6.
5. Secrets never appear in stored events, logs or displayed config.
6. `max_turns`/budget overruns terminate with exit 4 and a persisted session.
7. Full `cargo test` suite passes; `cargo check`/`clippy` stay clean.

---

## 12. Test & Verification Plan

- Unit tests inline in modules (state machine, approvals, parsing helpers…).
- Integration suites: `cli_integration`, `chat_integration`,
  `engine_integration`, plus replay round-trip tests.
- Release pipeline scripts build static musl binaries, run smoke tests
  (`--version`), package tarballs with SHA256SUMS.
