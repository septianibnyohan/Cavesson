# Product Requirements Document (PRD): Cavesson 2.0 — the provable agent

**Version:** 2.0 (draft) · **Status:** Planned · **Builds on:** `docs/PRD.md` (v1.6, remains the v1.x contract)

Status: **Product overview and roadmap.** This document states who Cavesson is
for, the problems it answers, what ships in the 2.0 line, what is deliberately
out, and how success is judged. It owns no behavior or bounds: `FSD.md` owns
observable behavior, `TRD.md` owns measurable rules, `SDD.md` owns structure,
and `PRD.md` v1.6 remains the contract for the v1.x CLI (its section numbers
are referenced from code comments and must remain stable). When this document
and an owner disagree, the owner wins and this document is corrected in the
same change.

Product IDs are stable: `PR-<AREA>-<n>` (`PRI` principles, `OUT` non-goals,
`REQ` requirements, `RSK` risks, `OQ` open questions).

---

## 1. Product Statement

Cavesson is a small, fast, deterministic CLI harness for code-editing agents
in local repositories. One static Rust binary runs the agent loop over cloud
LLM APIs and MCP tools, records every step as an event in SQLite WAL, and can
prove afterwards — by hash-verified offline replay — exactly what the agent
did, saw, and spent. Version 2.0 keeps that guarantee as the moat and adds
what a daily driver needs: data portability, cost visibility, mid-run
steering, diagnostics, and a CI contract.

**Positioning in one line:** the agent you can prove didn't do anything you
didn't approve.

Competitors (goose, OpenCode) compete on surface area — desktop apps, hosted
services, 75–85 provider catalogs, recipes, voice, mobile. Cavesson competes
on **trust and verifiability**: replay, audit, budgets, and a binary small
enough to read the source of.

## 2. Problems and Positioning

| # | Problem | Who feels it | How Cavesson answers |
|---|---|---|---|
| P-1 | Agent runs are opaque; after a failure you cannot tell what the model saw vs. did | engineers, security reviewers | Event-sourced sessions, `sessions inspect`, secret-redacted audit log (v1.x, kept) |
| P-2 | Failures are non-reproducible: re-running hits the live model and costs money | engineers, CI owners | **Hash-verified mock replay, offline** — extended to CI artifacts in 2.0 (PR-REQ-6) |
| P-3 | Agent session data is trapped in one tool's private format | teams migrating or archiving | Session export/import incl. Claude Code / Codex JSONL import (PR-REQ-1) |
| P-4 | Spend is invisible until the invoice arrives | teams, individuals | `cavesson stats` from the event log: per day/model/tool/project, JSON output (PR-REQ-2) |
| P-5 | A long run cannot be steered; cancel is binary | all users | Queue-and-steer during a run (PR-REQ-3) |
| P-6 | Long sessions drift; there is no way back to a good state | all users | Fork and revert-to-checkpoint (PR-REQ-4) — checkpoints already exist |
| P-7 | "Why is it broken?" requires archaeology | all users | `cavesson doctor`: end-to-end health check (PR-REQ-5) |
| P-8 | Agent tooling claims safety it does not have | security reviewers | Honest boundary docs: guardrail-not-sandbox language (PR-REQ-9) |

Differentiators to preserve (do not regress):

1. **Deterministic offline replay** with SHA-256 verification and exit code 6 on mismatch. Neither goose nor OpenCode offers this.
2. **Formal state machine + idempotency journal** with explicit `ambiguous_after_crash` semantics — honesty about recovery where competitors only promise "durable".
3. **One static musl binary**, no runtime ecosystem required.
4. **Redaction on every writer** (events, logs, display, config).

## 3. Personas

| Persona | Primary job | Primary surface | Served by |
|---|---|---|---|
| Terminal developer | Get a change made and verified in one repo | `run`, `chat`, `tui` | v1.x contract |
| CI / automation engineer | Run the agent headless and parse the result deterministically | `run --json`, exit codes, replay bundles | PR-REQ-6 |
| Team lead / archivist | Keep and audit what agents did; move sessions between tools | `sessions export/import`, `stats` | PR-REQ-1, PR-REQ-2 |
| Security reviewer | Verify the agent stayed inside its boundary | replay, audit log, doctor, boundary docs | PR-REQ-5, PR-REQ-9 |
| App embedder (2.1+) | Drive the agent from another application | library crate, ACP stdio | PR-REQ-7 |

## 4. Product Principles

- **PR-PRI-1 Provable by default.** Every run MUST be inspectable and, when recorded with the mock provider or replayable, verifiable offline. New features MUST NOT bypass the event log.
- **PR-PRI-2 Local-first, no phone-home.** Sessions, config, keys and stats live on the machine. Cavesson ships no product analytics; OTLP export is opt-in and redacted (v1.x, kept).
- **PR-PRI-3 Durable before visible.** An accepted prompt and a tool call are persisted events before they are displayed work (v1.x event sourcing, kept).
- **PR-PRI-4 Guardrails, not sandbox.** Permissions and the workspace jail make the agent legible and steerable; the product MUST NOT claim isolation. Users who need isolation MUST be pointed to a container or VM.
- **PR-PRI-5 Boring binary.** No hosted service is required for any 2.0 feature. No runtime ecosystem (node, python) at install time.
- **PR-PRI-6 No silent loss.** Truncation, skipped tool calls, redactions, and refusals MUST be reported to the user, not hidden.
- **PR-PRI-7 Small moat, deep.** Surface-area parity (desktop apps, provider catalogs, hosted services) is a non-goal; depth on replay, audit, budgets, and portability is the goal.
- **PR-PRI-8 Files over settings.** Prompts, recipes, and exported sessions are reviewable, diffable artifacts under version control.

## 5. Release Scope (2.0 line)

Priority scale: **P0** required for 2.0; regression blocks release. **P1** important, can trail. **P2** future (2.1+), direction only.

### 5.1 Data portability and visibility (P0)

| ID | Requirement | Priority |
|---|---|---|
| PR-REQ-1 | **Session export/import.** `cavesson sessions export <id> --format md\|json\|ndjson [--sanitize]` and `cavesson sessions import <file>`. JSONL importers for Claude Code and Codex session formats create an `imported` session: readable and inspectable, never replayable. `--sanitize` runs the SecretRedactor over the export. | P0 |
| PR-REQ-2 | **Cost and usage stats.** `cavesson stats [--since D] [--by day\|model\|tool\|project] [--json]` computed from the event log: token usage, estimated cost, tool-call counts, error counts. No new storage; events are already the source of truth. | P0 |
| PR-REQ-5 | **Diagnostics.** `cavesson doctor` checks, with pass/fail per item: config validity, env-file permissions, provider reachability (mock provider checks offline), each configured MCP server (`initialize` handshake + timeout), workspace-jail sanity, SQLite integrity, session-store disk space, and a redaction self-test. Non-zero exit on any FAIL; every FAIL names its cause and fix. | P0 |

### 5.2 Session control and long sessions

| ID | Requirement | Priority |
|---|---|---|
| PR-REQ-3 | **Steer and queue.** While a run streams, the user may enqueue a message (delivered after the current turn) or interrupt to redirect; both are recorded as events. Cancellation semantics (exit 3, grace period) are unchanged. | P1 |
| PR-REQ-4 | **Fork and revert.** `cavesson sessions fork <id> [--at <event>]` creates a new session from a checkpoint; `cavesson sessions revert <id> --to <checkpoint>` rolls the conversation back to a checkpoint. Workspace effects are reported, never silently undone (see PR-OUT-5). | P1 |

### 5.3 CI contract and reuse

| ID | Requirement | Priority |
|---|---|---|
| PR-REQ-6 | **Documented CI contract.** A stable, versioned contract: `run --json` emits NDJSON `UiEvent`s; exit codes 0–6 (PRD v1.6 §3.4) are the scripting contract; `--bundle-out <dir>` writes a self-contained session bundle (events + redacted trace) CI can archive; `replay --bundle <dir>` verifies an archived failed run offline, zero network. Includes a GitHub Actions example workflow in docs. | P0 |
| PR-REQ-8 | **Prompt files and recipes.** `run --prompt-file <path>`; a recipe is a TOML file (prompt, provider, model, mode, budget caps, allowed MCP servers) runnable via `cavesson run --recipe <path>`; recipes are plain files meant to be committed. No scheduler in 2.0 (see PR-OUT-7). | P1 |

### 5.4 Providers and models

| ID | Requirement | Priority |
|---|---|---|
| PR-REQ-10 | **Provider presets, not new adapters.** Ship config presets for OpenRouter, Ollama, and LM Studio via the existing OpenAI-compatible adapter; `cavesson config` wizard offers them. No new adapter code in 2.0. | P1 |

### 5.5 Trust and honesty

| ID | Requirement | Priority |
|---|---|---|
| PR-REQ-9 | **Boundary documentation.** PRD, README, and `--help` state plainly: approval modes and the workspace jail are guardrails, not an isolation boundary; `yolo` mode is documented container-only; secret redaction covers known secret shapes, not all possible secrets. | P0 |

### 5.6 Documentation

| ID | Requirement | Priority |
|---|---|---|
| PR-REQ-11 | **English-first docs.** README and all canonical `docs/` text in English; existing Indonesian content translated or removed. Release notes in English. | P0 |

### 5.7 Embedding direction (2.1, direction only)

| ID | Requirement | Priority |
|---|---|---|
| PR-REQ-7 | **Library API + ACP.** Publish the `cavesson` library crate with a documented, semver'd public API (engine, events, approvals, store), then an `acp` stdio subcommand implementing Agent Client Protocol so editors and apps can drive the same runtime. Out of scope for 2.0. | P2 |

## 6. Non-Goals

- **PR-OUT-1 Not an isolation boundary.** PR-PRI-4 restated as a shipping contract.
- **PR-OUT-2 Not a hosted service.** No Cavesson Console, accounts, or multi-tenant cloud in the 2.0 line; OTLP export remains the only outbound network feature and is opt-in.
- **PR-OUT-3 Not a desktop/GUI product.** The FLTK GUI and TUI remain separate crates consuming the library; the CLI is the reference surface. No new GUI work in 2.0.
- **PR-OUT-4 Not a model host or trainer.** Models come from providers; no local inference runtime, no fine-tuning.
- **PR-OUT-5 Not a workspace-undo system.** `revert` restores conversation state, not the filesystem. Git is the workspace's undo mechanism, and the product MUST say so instead of pretending otherwise.
- **PR-OUT-6 Not a provider-catalog product.** No goal of matching 75–85 provider lists; OpenAI-compatible + Anthropic-compatible + presets is the whole commitment.
- **PR-OUT-7 No scheduler in 2.0.** Cron/schedules are deferred; recipes are files, and running them on a schedule is the user's cron's job (which fits PR-PRI-8).
- **PR-OUT-8 Not exactly-once.** Recovery reconciles and flags ambiguous effects (`ambiguous_after_crash`); the product MUST NOT promise exactly-once provider requests or tool effects.

## 7. Success Measures

No client analytics ship (PR-PRI-2). Signals come from local surfaces, public
registries, and user reports a user chooses to share.

| Measure | Signal | Where it lives | Transmitted |
|---|---|---|---|
| Activation | `doctor` passing after first `config` | local, user-reported | no |
| Portability usage | export/import usage (issues, user reports) | local | no |
| Cost visibility | `stats` used in review workflows (anecdotal) | local | no |
| CI adoption | example-workflow forks; issues citing exit codes | GitHub | public |
| Replay trust | issues where a replayed bundle located the root cause | GitHub | public |
| Release health | patch releases per minor release ≤ 1 | release history | public |

Proposed targets are set per measure once a signal has a value worth
tracking; none are set here because they would be guesses.

## 8. Risks and Mitigations

| ID | Risk | Mitigation |
|---|---|---|
| PR-RSK-1 | Scope creep toward surface-area parity (desktop, catalogs, hosting) erodes the small-binary moat | PR-PRI-7 and §6; every 2.0 feature must route through the event log or be rejected |
| PR-RSK-2 | Foreign session importers (Claude Code/Codex) break on format drift | Imported sessions are read-only and non-replayable; importers degrade to "imported, unparseable fields dropped" with a reported warning (PR-PRI-6) |
| PR-RSK-3 | Steer/queue complicates the state machine and resume semantics | Feature-flagged; the v1.x state machine and exit codes remain the contract; new transitions get new event types only |
| PR-RSK-4 | `stats` cost estimates diverge from provider billing | Label output "estimate from recorded token counts"; document pricing caveats per provider |
| PR-RSK-5 | Doctor false negatives damage trust more than no doctor | Every check names its failure cause and the exact fix command; no silent probe timeouts |

## 9. Open Questions

- PR-OQ-1: Should ACP (PR-REQ-7) target 2.1, or wait for external feedback on the library API first?
- PR-OQ-2: Recipe TOML vs. reusing `.agent/config.toml` conventions — one schema or an overlay?
- PR-OQ-3: Import formats beyond Claude Code/Codex (e.g., goose sessions) — decide after PR-REQ-1 ships.
- PR-OQ-4: Should `stats` include per-tool wall-clock time, or tokens/cost only?
- PR-OQ-5: GUI crate (`gui/`, FLTK) — maintain, sunset, or fold into the TUI? Not decided here.

## 10. Traceability

| Area | Owner | Requirement IDs |
|---|---|---|
| CLI contract (v1.x, stable) | `docs/PRD.md` v1.6 §3 | exit codes, commands |
| Behavior spec for 2.0 features | `docs/FSD.md` | flows for PR-REQ-1..11 |
| Measurable rules | `docs/TRD.md` | acceptance criteria per requirement |
| Architecture | `docs/SDD.md` | event log as source of truth for stats/export |
| CI contract | `.github/workflows/`, docs | PR-REQ-6 |
| Boundary docs | README, `--help` | PR-REQ-9, PR-OUT-1 |

When this document and an owner disagree, the owner wins and this document is
corrected in the same change.