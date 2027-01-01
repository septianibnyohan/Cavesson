# Cavesson — Technical Requirements Document (TRD)

**Version:** 1.6.0 · **Status:** Implemented · **Companions:** `docs/FSD.md` (behavior), `docs/SDD.md` (architecture)

The TRD states *what* the system must guarantee and under what constraints.
Requirements are numbered (`FR-*`, `NFR-*`, `IF-*`, `AC-*`) so they can be
referenced from issues, reviews and tests. Product requirements (`PR-REQ-*`)
are owned by `docs/PRD-2.0.md`; §2.7 below maps them to measurable rules and
acceptance criteria without restating product scope.

---

## 1. System Summary

Cavesson is a single-binary AI coding-agent harness for terminal workflows.
It executes LLM-driven coding sessions that are:

- **deterministic and auditable** (full event log + replayable),
- **secure by default** (workspace jail, permissions, secret redaction),
- **crash-recoverable** (checkpoint after every step), and
- **budget-bounded** (turns, tokens, cost).

Delivery surfaces: `cavesson` CLI binary; Rust library (`cavesson`); a
separate TUI crate and desktop GUI crate consume the library.

---

## 2. Functional Requirements

### 2.1 Agent execution

- **FR-1** The system shall run an agent loop driven by a formal state
  machine with states `Idle, Planning, LlmStreaming, ToolValidating,
  ToolRunning, Checkpointing, Completed, Cancelled, Failed`; illegal
  transitions must be rejected at runtime.
- **FR-2** The loop shall support multi-turn tool use: the model may emit
  tool calls; each call is validated (JSON schema) before execution and its
  result appended to the conversation.
- **FR-3** `run` shall create a session, execute the prompt to a terminal
  state, persist all events, and print a final outcome (answer or error).
- **FR-4** `resume <session_id>` shall restore the latest checkpoint,
  reconcile any in-flight tool calls, and continue the run without
  re-executing completed steps.
- **FR-5** `chat` shall maintain an interactive multi-episode session per
  repository, supporting `--session <id>` and `--continue`, plus runtime
  switches (mode/provider/model) mid-session.
- **FR-6** Budget enforcement: the loop shall stop with exit code 4 when
  `max_turns` or configured token/cost budgets are exceeded.

### 2.2 Built-in tools

- **FR-7** The registry shall provide at least: `read_file`, `list_dir`,
  `search_code` (read-only) and `apply_patch`, `run_command`
  (mutating/privileged).
- **FR-8** `run_command` shall execute inside the workspace jail with a
  configurable timeout; patch application shall be hash-checked and
  deterministic.

### 2.3 Configuration

- **FR-9** Layered configuration with precedence: CLI flags > environment
  variables > repo config (`.agent/config.toml`) > global config > defaults.
- **FR-10** Providers: `openai`, `anthropic` (and anthropic-compatible
  `base_url`s), and `mock` (offline deterministic provider for tests and
  demos). Provider selection per invocation via flags or config.
- **FR-11** `config init|validate|show` shall bootstrap, verify and display
  (redacted) configuration; `config` with no subcommand launches an
  interactive setup wizard writing to repo or global scope.
- **FR-12** API keys shall be read from environment variables named in
  config (`api_key_env`) and never stored in plaintext output.

### 2.4 Session management & replay

- **FR-13** `sessions list|inspect|prune` shall enumerate, show details of,
  and clean up persisted sessions.
- **FR-14** `replay <session_id>` shall reproduce a completed session in
  `mock` mode (deterministic verification against recorded hashes) or
  `live` mode (re-running against real providers); hash mismatch exits 6.

### 2.5 MCP integration

- **FR-15** MCP servers shall be managed through an explicit allowlist
  (`mcp add/remove/list/test`); only allowlisted servers may connect, and
  their tools are exposed to the model with schema validation.

### 2.6 Approvals

- **FR-16** Approval modes shall gate privileged tools:
  - `Safe` (default): read tools auto-approved; `apply_patch` and
    `run_command` require interactive confirmation.
  - `Trusted`: patches auto; commands auto only against the allowlist.
  - `Yolo`: everything auto (documented as container-isolation-only).
- **FR-17** Cancellation (Ctrl-C / signal) shall interrupt the active run
  within a grace period, persist state, and exit with code 3.

---

## 3. Non-Functional Requirements

- **NFR-1 Reliability** — after any crash, `resume` shall reconstruct the
  session from SQLite checkpoints with no data loss of committed events.
- **NFR-2 Security** — file and command operations shall be confined to the
  repository root (`WorkspaceJail`); secrets shall be redacted from logs,
  stored events and displayed output (`SecretRedactor`).
- **NFR-3 Auditability** — every state transition, LLM interaction, tool
  call and event shall be persisted with monotonic turn ids; payloads are
  JSON.
- **NFR-4 Performance** — CLI startup and pure-CLI commands (`config show`,
  `sessions list`, `mcp list`) shall complete in well under one second;
  LLM streaming shall render incrementally.
- **NFR-5 Portability** — Linux/macOS/Windows; no external services
  required beyond configured LLM providers; `mock` provider enables fully
  offline operation.
- **NFR-6 Maintainability** — no source file above ~1,000 LOC outside
  `agent/loop_.rs`; public API changes only via `lib.rs` re-exports;
  `cargo check` must stay warning-free; clippy-clean except documented
  exceptions.
- **NFR-7 Observability** — optional OTLP export of traces/metrics;
  structured `UiEvent` stream consumable by any sink (terminal, JSON,
  markdown, TUI/GUI).

---

## 4. External Interfaces

- **IF-1 CLI** — 18 subcommands grouped as: `run`, `chat`, `tui`, `resume`,
  `replay`, `sessions {list,inspect,prune}`, `config [init,validate,show]`,
  `mcp {list,add,remove,test}` (+wizard). See `src/cli/types.rs`.
- **IF-2 Library API** — `cavesson::agent::*` (Agent, RunOptions,
  RunOutcome, StateMachine, Approver…), `cavesson::engine`, `cavesson::store`,
  etc., as declared in `src/lib.rs`.
- **IF-3 Storage** — SQLite at `.agent/state.db` with tables `schema_meta`,
  `sessions`, `events`, `checkpoints`, `tool_calls`, `llm_traces`,
  `episodic_memory`, `semantic_chunks`; staging area `.agent/staging`.
- **IF-4 Exit codes** — 0 OK · 1 fatal · 2 usage · 3 cancelled · 4 budget ·
  5 security · 6 hash mismatch (stable contract for scripting).
- **IF-5 Environment** — provider API-key env vars per config; existing
  environment always wins over saved key files loaded at startup.

---

## 5. Acceptance Criteria

- **AC-1** A fresh `run` with the `mock` provider completes end-to-end
  offline and produces a verifiable session bundle (covered by tests).
- **AC-2** Killing a run mid-session and invoking `resume` continues to a
  terminal state without duplicating completed tool calls.
- **AC-3** In `Safe` mode, no mutating tool executes without an approval
  decision; denied requests are recorded as events and respected.
- **AC-4** Replaying a completed session in mock mode with matching hashes
  exits 0; tampering with recorded data exits 6.
- **AC-5** Secret-looking strings never appear in stored events, logs or
  `config show` output (redaction tested).
- **AC-6** Exceeding `max_turns` terminates with exit code 4 and a
  persisted, inspectable session.
- **AC-7** `cargo test` passes entirely (unit + integration suites) and
  `cargo check`/`cargo clippy` report no new warnings.

---

## 6. Constraints and Assumptions

- Single-user, single-repository-per-invocation model; concurrency between
  agents is out of scope.
- SQLite (embedded) chosen deliberately for zero-dependency persistence.
- The TUI and GUI are separate crates; the core makes no assumptions about
  the presentation layer beyond the `EventSink` interface.
- Cost tracking uses provider-reported token counts; hard USD limits are
  advisory ceilings configured per deployment.

---

## 7. Risks and Mitigations

| Risk                                   | Mitigation                                              |
|----------------------------------------|---------------------------------------------------------|
| Prompt-injection via tool results      | Jail + permission model + approval gates; read-only tools clearly separated |
| Crash between tool side effect and checkpoint | Reconcile in-flight tool calls on resume (hash-checked)|
| Secret leakage                         | Central `SecretRedactor` on every persisted/displayed payload |
| Provider API drift                     | Provider abstraction with `mock` parity tests           |
| Large modules rotting                  | Enforced split policy + maintainability notes in SDD §9 |

---

### 2.7 Measurable rules for 2.0 features (planned; owner: PRD-2.0)

Each rule is testable and bounded; behavior lives in FSD §9, structure in
SDD §10, rendering in `docs/ui-ux.md`. No rule here may require a hosted
service, new outbound network calls, or writes outside `.agent/`.

- **TR-2.1 Export/import (PR-REQ-1)** — `sessions export --sanitize` output
  contains zero strings matching the `SecretRedactor` known-secret corpus
  (tested against fixture events); exports round-trip through their format
  parser losslessly for Cavesson-native sessions; imported foreign sessions
  expose no replay affordance and dropped fields produce ≥ 1 warning event.
- **TR-2.2 Stats (PR-REQ-2)** — `stats` results are computed only from
  `events`/`tool_calls` rows (no schema additions); recomputing over the same
  log twice yields identical numbers; every cost figure renders with an
  "estimate" label; `--json` emits one object per group plus totals.
- **TR-2.3 Steer & queue (PR-REQ-3)** — enqueue during streaming delivers
  after the current turn exactly once and persists `queued` + `delivered`
  events; cancellation keeps exit code 3 semantics unchanged; state-machine
  transitions introduced by steering are additive (existing legal-edge table
  unmodified).
- **TR-2.4 Fork & revert (PR-REQ-4)** — fork copies exactly the events up to
  and including the named checkpoint; revert drops precisely the events after
  the checkpoint and touches zero workspace files (verified by directory
  hash before/after); both confirmations render counts, never silence.
- **TR-2.5 Doctor (PR-REQ-5)** — each of the eight checks returns pass/fail
  deterministically; any FAIL produces exit ≠ 0 and a message containing both
  a cause and a fix command; the MCP probe enforces its timeout (no silent
  hang); mock-provider mode completes doctor fully offline.
- **TR-2.6 CI contract (PR-REQ-6)** — `run --json` output parses as NDJSON
  line-by-line; `replay --bundle <dir>` performs zero network I/O (offline
  test); tampered bundle exits 6 naming the first divergent event id; exit
  codes match the v1.x table exactly.
- **TR-2.8 Recipes (PR-REQ-8)** — recipe TOML validates against a published
  schema; unknown/invalid keys fail with exit 2 naming the field; a recipe's
  budget caps are enforced by the existing loop (no bypass path); running the
  same recipe twice with the mock provider produces identical events except
  timestamps.
- **TR-2.9 Boundary wording (PR-REQ-9)** — `--help` text for modes and jail
  contains no isolation/sandbox claims (grep-tested); redaction docs state
  the known-shapes limitation explicitly.
- **TR-2.11 English-first (PR-REQ-11)** — canonical `docs/` and README text
  passes a language check (no untranslated blocks); release notes ship in
  English.

Acceptance when implemented: each TR-n lands with integration tests in
`tests/` following AC-1..AC-7 conventions; `cargo test` stays green (AC-7).

---

## 8. Traceability

Requirements map onto the architecture described in `docs/SDD.md`:
state machine → SDD §4.1; CLI surface → SDD §5; storage → SDD §6.2;
security → SDD §6.3; exit codes → SDD §6.1; 2.0 additions (§2.7) → SDD §10.
Tests referenced in §5 live in `tests/` and inline `#[cfg(test)]` modules.
Product ownership: `PR-REQ-*` in `docs/PRD-2.0.md` → FSD §9 behavior →
TRD §2.7 rules → SDD §10 structure.
