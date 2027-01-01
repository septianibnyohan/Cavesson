# Cavesson — Functional Specification Document (FSD)

**Version:** 1.6.0 · **Status:** Implemented · **Companions:** `docs/TRD.md` (requirements), `docs/SDD.md` (architecture)

2.0 line: §9 owns observable behavior for the planned features in
`docs/PRD-2.0.md`; interface rules are owned by `docs/ui-ux.md`. Sections 1–8
describe the shipped v1.x contract and remain stable while `docs/PRD.md`
v1.6 is the CLI contract reference.

The FSD describes system behavior from a user's and integrator's perspective:
features, commands, interactions, outputs and edge cases. Requirement IDs
(`FR-*`) reference the TRD; design references point to the SDD.

---

## 1. Overview

Cavesson (`cavesson`) is a terminal AI coding-agent harness. A user points it
at a repository, gives a prompt, and the agent plans, calls tools (read
files, patch, run commands), checkpoints every step and finishes with an
answer — all under security gates and budget limits. Sessions survive crashes
(`resume`), can be audited and replayed (`replay`), and can be used
interactively (`chat`) or via a separate TUI/GUI front-end.

Actors:
- **Developer** — runs commands in a repository working tree.
- **Integrator** — embeds the `cavesson` Rust library or builds a front-end
  against the `EventSink`/library API.

---

## 2. Command-Line Features

All commands operate on the repository root of the current working directory.
Global conventions: `--json` switches output to machine-readable JSON lines;
exit codes follow the stable contract (0 OK, 1 fatal, 2 usage, 3 cancelled,
4 budget, 5 security, 6 hash mismatch).

### 2.1 `cavesson run` (FR-3, FR-6)

Start a new agent session for one prompt.

```
cavesson run --prompt "fix the failing test" [--session ID] [--mode safe|trusted|yolo]
    [--max-turns N] [--timeout SECS] [--provider openai|anthropic|mock]
    [--model NAME] [--base-url URL] [--approve-pending] [--json]
```

Behavior:
1. Load layered configuration (flags > env > repo config > global config).
2. Build providers/router, connect allowlisted MCP servers, open the store.
3. Drive the state machine turn-by-turn until a terminal state.
4. Print outcome (final answer, turn count, or error); persist everything.

`--approve-pending` pre-approves approvals queued by a previous interrupted
run. Budget overrun exits 4; security violation exits 5.

### 2.2 `cavesson resume <session_id>` (FR-4)

Resume the most recent checkpoint of a session: reconciles tool calls that
were in flight when the process died (completed ones are not re-executed),
then continues driving the loop. Same flags as `run`. Exits 2 if the session
id is unknown.

### 2.3 `cavesson chat` (FR-5)

Interactive REPL, one *episode* per prompt inside a chat session:

```
cavesson chat [--session ID | --continue] [same overrides as run]
```

- Without flags: continues the latest chat session for this repo, or starts
  a new one.
- Multi-line input supported in the TTY editor (configurable continuation
  key, e.g. trailing backslash + Enter).
- Slash commands (see §3.2); a failing slash command never kills the REPL.
- `/exit` finalizes the session with status recorded in the store.

### 2.4 `cavesson sessions list|inspect|prune` (FR-13)

- `list` — table of stored sessions (id, status, turns, updated time) from
  `.agent/state.db`.
- `inspect <id>` — session details plus event/tool-call history (redacted).
- `prune` — delete finished/expired sessions and their events.

### 2.5 `cavesson replay <session_id>` (FR-14)

- Default **mock** mode: re-executes the recorded tool sequence
  deterministically and verifies recorded hashes; mismatch → exit 6.
- `--live`: re-runs against real providers for regression comparison.
- `--json` emits the replay report.

### 2.6 `cavesson config` (FR-9…12)

- `config` (no subcommand) — interactive wizard: chooses scope (`--repo` or
  `--global`), provider, model, API-key env var name; validates the result.
- `config init [--force] [--repo|--global]` — write default template.
- `config validate` — load merged config, print OK line + sources.
- `config show` — pretty-printed effective config with secrets redacted.

### 2.7 `cavesson mcp list|add|remove|test` (FR-15)

Manages the MCP server allowlist stored in repo config:
`add` records name+command, `remove` deletes, `list` shows configured
servers, `test <name>` connects and reports tools. Non-allowlisted servers
are refused at runtime with a security error (exit 5).

### 2.8 `cavesson tui [args…]`

Launches the separate `cavesson-tui` binary, forwarding arguments; exits 1
with instructions if the binary is not found.

---

## 3. Interactive Session Behavior

### 3.1 Agent loop as observed by the user

Each turn follows: **plan → stream assistant text → validate & run tool
calls → checkpoint**. The user sees streamed deltas, per-tool start/finish
lines with summaries, turn counters (`turn/max`), metrics, and approval
prompts when required. Terminal states render an explicit final status; the
process exits with the mapped code.

### 3.2 Slash commands in `chat` (parsed in `engine::parse_slash`)

| Command            | Effect                                              |
|--------------------|-----------------------------------------------------|
| `/help`, `/?`      | show help                                            |
| `/exit`, `/quit`, `/q` | finalize session and exit                        |
| `/new`, `/clear`   | start a new chat session                             |
| `/session`         | show active session info                             |
| `/sessions`        | list stored sessions                                 |
| `/resume <id>`     | switch to another chat session                       |
| `/mode <safe\|trusted\|yolo>` | change approval mode mid-session      |
| `/model <name>`    | switch model                                         |
| `/cost`            | token/cost summary so far                            |
| `/context`         | working-context contents                             |
| `/compact`         | token-budget compaction of history                   |
| `/config`          | effective configuration (redacted)                   |
| `/mcp`             | MCP server status                                    |
| `/replay <id>`     | replay another session inline                        |
| `/export [arg]`    | export session data                                  |

Unknown `/commands` reply with an error line but do not end the episode.

### 3.3 Approvals (FR-16)

When a privileged tool call occurs, the front-end receives an `Approval`
event containing tool, arguments summary and permission level, and waits for
one of: approve once / always allow / deny. In non-interactive contexts the
default is deny (or auto only in `yolo`). Decisions are persisted as events.

### 3.4 Cancellation (FR-17)

Ctrl-C signals cancellation; the run stops within a grace period, state is
persisted, and the process exits 3. A second signal escalates to immediate
exit. Cancelled sessions can be resumed.

---

## 4. Memory & Context Features

- **Working context** — assembled per prompt from repo facts plus retrieved
  memory; injected into the system prompt.
- **Episodic memory** — decisions/resolved errors recorded per repo hash
  with TTL; recalled by relevance during later prompts (`recall`, `recent`).
- **Compaction** — `/compact` (and automatic budget pressure) summarizes
  older history while preserving recent turns verbatim.

---

## 5. Output Formats

- **Human** — colored terminal rendering via the `Ui` sink.
- **JSON lines** (`--json`) — one structured object per event, suitable for
  pipelines; same events drive markdown rendering (`md` module).
- **Markdown exports** — session/report documents generated by `md`.

---

## 6. Error Behavior (user-visible)

| Situation                    | Visible result                                   | Exit |
|------------------------------|--------------------------------------------------|------|
| Bad flag / unknown session   | usage message                                    | 2    |
| Ctrl-C                       | "cancelled" notice, resumable                    | 3    |
| Budget exceeded              | budget message with turn/token totals            | 4    |
| Jail/permission/secret violation | security error `[CODE]: msg`                | 5    |
| Replay hash mismatch         | mismatch report naming the differing record      | 6    |
| Provider/network failure     | error line; session persisted as failed          | 1    |

Every failure path still writes events/checkpoints, so `resume` works after
any of them (except usage errors, which never started a session).

---

## 7. Library / Front-End Integration

Integrators use the crate API rather than the CLI:

- `engine` — the shared chat machine: `ChatOptions`, slash-command parsing,
  episodes, approver plumbing (SDD §3).
- `agent` — programmatic runs: build an `Agent`, call `run(RunOptions)`,
  handle `RunOutcome`; subscribe via `EventSink`.
- `store` — direct access to sessions/events/checkpoints for custom UIs.

Front-ends (TUI, GUI) implement `EventSink` and an approver channel; they add
no engine logic of their own.

---

## 8. Feature Traceability

- §2.1–2.8 ↔ TRD FR-3…FR-15; §3.3 ↔ FR-16; §3.4 ↔ FR-17.
- Behavioral guarantees ↔ TRD AC-1…AC-7.
- Implementation mapping ↔ SDD §4 (agent), §5 (cli), §6 (contracts).
- 2.0 behavior flows (§9) ↔ PRD-2.0 PR-REQ-1..11; measurable acceptance ↔ TRD §2.7.

---

## 9. Behavior Flows for 2.0 Features (planned)

Requirement IDs reference `docs/PRD-2.0.md`; acceptance criteria land in
TRD §2.7; rendering of every surface below is specified in `docs/ui-ux.md`
(§3 event contract, §4 interaction model). This section states only what the
user observes — no structure (SDD) or bounds beyond the PRD.

### 9.1 Session export & import (PR-REQ-1)

`cavesson sessions export <id> --format md|json|ndjson [--sanitize]` writes a
reviewable file artifact. With `--sanitize`, every payload passes through the
existing `SecretRedactor` before writing; redaction markers report count and
category only, never values. `sessions import <file>` accepts Cavesson bundles
plus Claude Code and Codex JSONL formats, creating an `imported` session:
readable and inspectable like any session, but replay affordances are absent,
not merely disabled. Unparseable foreign fields are dropped with a warning
event — loss is reported, never silent.

### 9.2 Cost and usage stats (PR-REQ-2)

`cavesson stats [--since D] [--by day|model|tool|project] [--json]` computes
token usage, estimated cost, tool-call counts and error counts from the event
log alone — no new storage, no new tables. Cost is always labelled an
estimate derived from recorded token counts; provider pricing caveats belong
to the documentation, not the numbers.

### 9.3 Diagnostics (PR-REQ-5)

`cavesson doctor` checks config validity, env-file permissions, provider
reachability (offline when using the mock provider), each allowlisted MCP
server (`initialize` handshake with timeout), workspace-jail sanity, SQLite
integrity, session-store disk space, and a redaction self-test. Each item
prints pass/fail; every failure names its cause and the exact fix command.
Any FAIL yields a non-zero exit. No probe times out silently.

### 9.4 Steering and queueing (PR-REQ-3)

While a run streams, a message typed and submitted is enqueued and delivered
after the current turn; both enqueue and delivery are persisted events. First
interrupt request means "stop after this tool call"; a second escalates to
full cancellation on the unchanged v1.x path (exit 3, grace period). The UI
always states which semantics it applied.

### 9.5 Fork and revert (PR-REQ-4)

`sessions fork <id> [--at <event>]` creates a new session from a checkpoint
and confirms with a copy summary ("N events copied"). `sessions revert <id>
--to <checkpoint>` rolls conversation state back and reports exactly which
events will be dropped. Workspace files are never touched: the output says so
explicitly and points at git (PR-OUT-5 made visible).

### 9.6 CI contract surfaces (PR-REQ-6)

`run --json` emits NDJSON `UiEvent`s; exit codes 0–6 (PRD v1.6 §3.4) are the
scripting contract. `run --bundle-out <dir>` writes a self-contained bundle
(events + redacted trace); `replay --bundle <dir>` verifies an archived
failed run fully offline with zero network access. Hash mismatch exits 6 and
names the first divergent event.

### 9.7 Prompt files and recipes (PR-REQ-8)

`run --prompt-file <path>` reads the prompt from a file. A recipe is a TOML
file (prompt, provider, model, mode, budget caps, allowed MCP servers) run via
`run --recipe <path>`. Recipes are plain, committable files; there is no
scheduler in 2.0 (PR-OUT-7). Invalid recipes fail as usage errors (exit 2)
naming the offending field.

### 9.8 Provider presets and boundary wording (PR-REQ-9/10)

The config wizard offers OpenRouter, Ollama and LM Studio presets over the
existing OpenAI-compatible adapter — no new adapters. All user-facing help
states plainly that approval modes and the jail are guardrails, not an
isolation boundary; `yolo` is documented container-only; redaction covers
known secret shapes, not all secrets.
