# Cavesson — Software Design Document (SDD)

**Version:** 1.6.0 · **Status:** Implemented · **Language:** Rust (edition 2021)

This document describes the architecture of Cavesson, a deterministic, secure,
crash-recoverable AI coding-agent harness. It is written for maintainers:
it explains *how* the system is structured and *why*, so changes can be made
without re-deriving the design from the code.

---

## 1. Purpose and Scope

Cavesson runs LLM-driven coding sessions with hard guarantees:

- **Determinism & auditability** — every step is recorded in SQLite; any
  session can be replayed byte-for-byte (`cavesson replay`).
- **Security** — workspace jail, permission model with approval modes, secret
  redaction, MCP allowlist.
- **Crash recovery** — checkpoints after every step; `cavesson resume`
  continues from the last checkpoint.
- **Budget control** — turn budgets and cost/token limits enforced by the
  agent loop.

Three delivery surfaces share one core library:

| Surface        | Crate          | Role                                        |
|----------------|----------------|---------------------------------------------|
| CLI binary     | `src/main.rs`  | Thin dispatcher over `cli` module           |
| Library        | `src/lib.rs`   | All engine logic (`cavesson::…`)            |
| TUI / GUI      | `tui/`, `gui/` | Separate crates consuming the library       |

---

## 2. Repository Layout

```
src/
  main.rs        CLI entry point (parse args → dispatch; ~140 lines)
  lib.rs         Public module surface of the library
  cli/           Command-line layer (see §5)
  agent/         Agent loop & state machine (see §4)
  chat.rs        Chat session shell around engine
  config.rs      Layered configuration (global < repo), wizard-friendly
  engine.rs      The single chat machine used by all surfaces
  error.rs       HarnessError + exit-code contract
  llm.rs         Providers, streaming, ModelRouter, tool-call parsing
  mcp.rs         MCP client hub with allowlist enforcement
  md.rs          Markdown rendering of events/reports
  memory.rs      Working memory, episodic + semantic memory managers
  observe.rs     OpenTelemetry/OTLP exporter, metrics
  patch.rs       Deterministic patch application with hash checks
  replay.rs      Mock/live session replay with hash verification
  schema.rs      JSON-schema validation for tool arguments
  security.rs    Permissions, WorkspaceJail, SecretRedactor, approvals
  store.rs       SQLite persistence (sessions, events, checkpoints…)
  tools.rs       ToolRegistry, sandboxed command execution, built-ins
  util.rs        Hashing, ids, time helpers
tests/           Integration tests (CLI, chat, engine)
tui/ gui/        Terminal UI and desktop GUI crates (out of scope here)
```

Dependency direction: `main.rs → cli → {lib modules}`; `lib` modules depend
on each other only through declared imports (no cycles).

---

## 3. Runtime Layers

```
┌──────────────────────────────────────────────────────┐
│  CLI (src/cli/*)  ·  TUI  ·  GUI                      │  presentation
├──────────────────────────────────────────────────────┤
│  engine.rs — chat machine (episodes, slash cmds)      │
│  agent/   — one-shot run loop + formal state machine  │  orchestration
├──────────────────────────────────────────────────────┤
│  llm · tools · patch · mcp · memory · security        │  capabilities
├──────────────────────────────────────────────────────┤
│  store (SQLite) · observe (OTLP) · config · error     │  foundations
└──────────────────────────────────────────────────────┘
```

The `engine` holds the interactive chat machine; `agent` drives one-shot
runs (`run`, `resume`) using the same building blocks. Both persist through
`store` and emit UI events through an `EventSink`.

---

## 4. Agent Module (`src/agent/`)

Decomposed from the original 2,500-line `agent.rs`. Module map lives in
`src/agent/mod.rs`; re-exports keep the public API (`cavesson::agent::*`)
stable.

| File             | Responsibility                                                        | ~LOC |
|------------------|-----------------------------------------------------------------------|------|
| `mod.rs`         | Docs, re-exports, shared types (`Agent`, `RunOptions`, `RunOutcome`, `SessionCtx`) | 125 |
| `state.rs`       | Formal state machine: `State`, legal transitions, `StateMachine`      | 194 |
| `approval.rs`    | `ApprovalRequest`, `Approver` trait; Auto/Interactive/Deny impls      | 78  |
| `ui.rs`          | `Ui`, `EventSink`: terminal / JSON-lines / markdown output            | 185 |
| `cancel.rs`      | `CancelHandle` (tokio `CancellationToken` holder for Ctrl-C)          | 49  |
| `core.rs`        | `Agent::build` (providers, router, MCP hub, store, jail) + helpers    | 137 |
| `run.rs`         | Entry points: `run` → `fresh` \| `resume`                             | 213 |
| `session.rs`     | Chat sessions, episodes, runtime mode switches                        | 493 |
| `loop_.rs`       | Main drive loop: turn driving, tool execution, terminal states        | 961 |
| `checkpoint.rs`  | Checkpoint snapshot/persist after every step                          | 50  |
| `helpers.rs`     | `ToolPhaseOutcome`, `truncate`, `summarize_args`, tool-result insert  | 73  |
| `bundle.rs`      | Session-bundle loading, provider/router construction helpers          | 71  |

### 4.1 State machine (PRD §7)

```
Idle → Planning → LlmStreaming → ToolValidating → ToolRunning
                     ↑                │               │
                     └── (tools done) ←┘               ↓
                                            Checkpointing → Planning (next turn)
                                                    ↘ Completed
Sinks: Cancelled (Ctrl-C / budget), Failed (error), reachable from most states.
```

`StateMachine::transition` rejects illegal edges at runtime, so bugs surface
as errors rather than silent misbehaviour. `loop_::drive` is the only place
that advances the machine.

### 4.2 Key types

- `Agent` — assembled runner holding config, store, jail, tool registry,
  model router, MCP hub, approver, cancel handle, UI sink, OTLP exporter.
- `RunOptions` / `RunOutcome` — request/result of one-shot runs
  (`session_id`, status, exit code, final answer, error).
- `SessionCtx` — per-episode mutable context (turn counters, message log,
  completed tool calls, validation retry count).

---

## 5. CLI Layer (`src/cli/`)

Decomposed from the original 1,200-line `main.rs`. `src/main.rs` now only
parses arguments and routes `Commands::*` variants to `cmd_*` handlers.

| File            | Responsibility                                              | ~LOC |
|-----------------|-------------------------------------------------------------|------|
| `types.rs`      | clap definitions: `Cli`, `Commands`, `SessionsCmd`, `ConfigCmd`, `McpCmd` | 182 |
| `mod.rs`        | Re-exports for the dispatcher                              | 26  |
| `shared.rs`     | `pick_approver`, `print_outcome`, signal handler, `parse_duration` (+ unit tests) | 130 |
| `run.rs`        | `cmd_run`, `cmd_resume`                                    | 80  |
| `chat.rs`       | `cmd_chat` → delegates to `cavesson::chat`                 | 32  |
| `session.rs`    | `cmd_sessions list/inspect/prune`                          | 155 |
| `config_cmds.rs`| `cmd_config init/validate/show`                            | 78  |
| `wizard.rs`     | Interactive provider-setup wizard                          | 346 |
| `mcp.rs`        | `cmd_mcp list/add/remove/test`                             | 86  |
| `replay.rs`     | `cmd_replay mock/live`                                     | 92  |
| `tui.rs`        | Hand-off to `cavesson-tui`, path helpers                   | 73  |

Design rule: handlers receive explicit parameters (not the `Cli` struct),
which keeps `main.rs` a pure dispatcher and makes each subcommand testable.

---

## 6. Cross-Cutting Contracts

### 6.1 Errors and exit codes (`error.rs`)

| Code | Constant           | Meaning                     |
|------|--------------------|-----------------------------|
| 0    | `EXIT_OK`          | success                     |
| 1    | `EXIT_FATAL`       | fatal/internal error        |
| 2    | `EXIT_USAGE`       | usage/argument error        |
| 3    | `EXIT_CANCELLED`   | user cancellation           |
| 4    | `EXIT_BUDGET`      | budget exceeded             |
| 5    | `EXIT_SECURITY`    | security violation          |
| 6    | `EXIT_HASH_MISMATCH` | replay hash mismatch      |

`HarnessError` variants map 1:1 onto these codes via `exit_code()`.

### 6.2 Persistence (`store.rs`)

Layered configuration precedence: CLI flags > environment > repo config
(`.agent/config.toml`) > global config. SQLite database defaults to
`<repo>/.agent/state.db`. Tables: `schema_meta`,
`sessions`, `events`, `checkpoints`, `tool_calls`, `llm_traces`,
`episodic_memory`, `semantic_chunks`. Every event payload passes through
`SecretRedactor` before storage. Schema versioning via `schema_meta` enables
migrations.

### 6.3 Security model (`security.rs`)

- `Permission` levels mapped per tool via `permission_for`.
- `WorkspaceJail` confines file/shell operations to the repo root.
- `SecretRedactor` scrubs secrets from logs, events and displayed output.
- Approval modes (`ApprovalMode`) gate write/exec tools:
  - `Safe` (default) — read tools auto; `apply_patch` & `run_command` need
    interactive confirmation.
  - `Trusted` — `apply_patch` auto; `run_command` auto only when matching
    the allowlist.
  - `Yolo` — everything auto (isolated containers only).

  `Approver` implementations (Auto / Interactive / Deny) decide per request.

### 6.4 Observability (`observe.rs`)

Optional OTLP export plus local metrics; every state transition, tool call
and LLM interaction emits structured `UiEvent`s consumed by sinks.

---

## 7. Data Flow — One Run

1. `cli::cmd_run` builds `CliOverrides` → layered `config::load`.
2. `Agent::build` wires providers, router, MCP hub, store, jail, approver.
3. `agent::run` → `fresh` creates a session row + first checkpoint.
4. `loop_::drive` iterates: plan → stream LLM → validate tool calls →
   execute tools (jail + approval + budget checks) → checkpoint → repeat.
5. Terminal state writes final session status; `print_outcome` renders the
   result; process exits with the contract code (§6.1).
6. On crash, `cmd_resume` loads the latest checkpoint, reconciles in-flight
   tool calls, and re-enters `drive`.

---

## 8. Testing Strategy

- Unit tests inline (`agent`, `cli/shared`, `md`, …) — 78 lib tests.
- Integration tests in `tests/`: `cli_integration`, `chat_integration`,
  `engine_integration`, plus replay round-trips.
- Verification gates: `cargo check` (zero warnings), `cargo clippy`,
  `cargo test` (all green).

---

## 9. Maintainability Notes

- Largest remaining file: `agent/loop_.rs` (~960 LOC). Natural follow-up
  split if it grows: tool-execution phase vs. terminal-state handling.
- Visibility convention: cross-module internals use `pub(crate)`; the
  crate's public surface is defined exclusively by `lib.rs` re-exports.
- The `Result` name collides between `clap` and `error` inside `cli/`
  handlers; signatures therefore spell out `cavesson::error::Result<i32>`.
- Adding a subcommand = new variant in `cli/types.rs` + handler module +
  one arm in `main.rs`; no other wiring required.
