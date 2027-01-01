# UI/UX Design: Cavesson 2.0 — terminal-first by contract

**Version:** 2.0 (draft) · **Status:** Planned · **Companion to:** `PRD-2.0.md`

Status: **Interface specification and working mockup.** This document states
the interaction model, the surfaces that expose it, the components, the visual
tokens, and the states every client must render. It is paired with a working
prototype (`ui/`, open `ui/index.html` in any browser — no build step, no
dependencies, no network access) so the design can be exercised instead of
imagined.

Status: it owns no behavior and no bounds. `FSD.md` owns observable behavior,
`TRD.md` owns measurable rules, `SDD.md` owns structure, and `PRD-2.0.md`
owns product principles (`PR-PRI-*`) and requirements (`PR-REQ-*`). When this
document and an owner disagree, the owner wins and this document is corrected
in the same change.

---

## 1. Design principles (derived from PR-PRI-*)

Every principle is a rule the interface MUST satisfy. IDs map to
`docs/PRD-2.0.md` §4.

| ID | Principle | Rule for the interface |
|---|---|---|
| UX-1 (PR-PRI-1) | Provable by default | Every surface shows the session id and exposes inspect/replay. A run that cannot be proven says so visibly; there is no "silent success". |
| UX-2 (PR-PRI-2) | Local-first | No screen ever asks for an account, sign-in, or telemetry consent. API keys are referenced by env-var name, never pasted into a UI field that persists them. |
| UX-3 (PR-PRI-3) | Durable before visible | The transcript renders persisted events only. Streaming output is visually marked as provisional (`…streaming`) until the event lands in the store. |
| UX-4 (PR-PRI-4) | Guardrails, not sandbox | Approval dialogs say "approve" / "deny", never "isolate" or "safe". Any screen showing tool execution carries a persistent boundary note (jail root, mode) in the status line. |
| UX-5 (PR-PRI-6) | No silent loss | Truncation, redaction, skipped tool calls, denials, and budget stops are rendered as explicit, styled events — never collapsed, never abbreviated away. |
| UX-6 (PR-PRI-7) | Small moat, deep | Terminals are the reference surface. Every feature must be fully operable by keyboard alone; GUI affordances are additive, never required. |
| UX-7 (PR-PRI-8) | Files over settings | Prompts, recipes, and exports are shown as file paths and links, not opaque blobs. |

## 2. Surfaces

| Surface | State | Role | Owning requirement |
|---|---|---|---|
| `cavesson run --json` (NDJSON) | ships in 1.x | Machine surface: `UiEvent` stream + exit codes. The contract CI builds on. | PR-REQ-6 |
| `cavesson run` / `chat` (plain terminal) | ships in 1.x | Headless + interactive reference surface. | v1.x contract |
| `cavesson tui` (separate crate) | ships in 1.x | Full-screen surface; consumes `UiEvent`s only. | PR-PRI-6 |
| `doctor` / `stats` / `sessions export` output | 2.0 (PRD-2.0) | Diagnostic, reporting, portability surfaces. | PR-REQ-1/2/5 |
| GUI crate (FLTK) | 1.x, decision pending | Optional; renders the same `UiEvent` stream. | PR-OQ-5 |
| ACP client (editor/app) | 2.1 direction | Library + stdio protocol. | PR-REQ-7 |

**Parity rule (UX-6):** a feature is not "shipped" until the plain-terminal
surface can do it. TUI/GUI/GUI render `UiEvent`s; they own no state of their
own (PR-PRI-3, one event log).

## 3. The `UiEvent` rendering contract

All surfaces render the same event vocabulary. Canonical event kinds and how
each is displayed:

| Event | Terminal | TUI/GUI | Must show |
|---|---|---|---|
| `TurnStart` | dim rule + turn # | timeline node | turn number, model, provider |
| `AssistantText` (streaming) | dim, marked `…` | provisional block | provisional until persisted (UX-3) |
| `ToolCallStart` | `▶ tool(name)` + approval state | node with state chip | kind: read / mutating / privileged |
| `ApprovalRequest` | blocking prompt: `[y]es / [a]lways / [n]o` | dialog, decision persisted | mode (`safe`/`trusted`/`yolo`) in the header |
| `ToolResult` | head+tail, truncation banner if clipped | collapsible node | bytes truncated, exit code (UX-5) |
| `Redaction` | `▮ redacted (n)` marker | badge, never expandable | count and category only (UX-5, UX-2) |
| `Checkpoint` | `◆ checkpoint` marker | timeline node | checkpoint id (anchor for fork/revert, PR-REQ-4) |
| `BudgetWarning` | amber line | banner | cap name, current vs. limit |
| `RunEnd` | summary + exit code | summary card | exit code with meaning (v1.x §3.4 table) |
| `Error` | red block, cause + fix hint | error card | cause, suggested fix (never a bare stack) |

**Exit-code semantics are part of the UI.** Every surface that ends a run
displays the exit code and its meaning; scripts and humans read the same
truth (UX-1).

## 4. Interaction model

### 4.1 The run view (reference: plain terminal)

```
cavesson 2.0 · session 0190a3f2 · mode safe · jail /home/u/proj · model claude-sonnet
──────────────────────────────────────────────────────────────
◆ turn 1
▶ read_file Cargo.toml                      ✓ 2.1 KB
▶ apply_patch src/engine.rs                 ? approve  [y]es  [a]lways  [n]o
  --- a/src/engine.rs
  +++ b/src/engine.rs
  @@ -41,6 +41,9 @@
  +    // bounded retry
  ▮ redacted (1)
◆ checkpoint 0190a3f2-7
──────────────────────────────────────────────────────────────
done · exit 0 · 12.4k in / 1.8k out · est. $0.043 · 8.2s
```

Fixed status line (top): version · session id · mode · jail root · model.
It never scrolls away — the boundary note is always one glance away (UX-4).

### 4.2 Approval prompt rules

- Blocking, explicit, keyboard-only: `y` once, `a` always (recorded as an
  event), `n` deny (also recorded). Default is **deny on timeout**.
- The prompt shows the full tool arguments (redacted) *before* the decision —
  no collapsed diffs at approval time.
- In `safe` mode the prompt is unavoidable; the UI never offers a
  "skip approval" affordance (UX-4).

### 4.3 Steering and queueing (PR-REQ-3)

- While streaming: type + Enter enqueues; the queued message appears as a
  dimmed `queued` chip and is delivered after the current turn.
- `Esc`/Ctrl+C: first press = "interrupt after this tool call", shown as a
  pending state; second press = cancel (exit 3 path). The UI states which
  one it heard (UX-5, no silent loss).

### 4.4 Fork and revert (PR-REQ-4)

- Checkpoints are visible anchors (`◆ checkpoint <id>`).
- `sessions fork <id> --at <event>` confirms with a summary: "new session
  <id> from checkpoint <id>; N events copied".
- `revert` prints exactly what will be rolled back and what it will **not**
  touch: *"conversation events after <ts> will be dropped; workspace files
  are not reverted — use git."* (PR-OUT-5 made visible.)

### 4.5 `doctor` output (PR-REQ-5)

```
cavesson doctor
  ✓ config        ~/.config/cavesson/config.toml valid
  ✓ env file      ~/.config/cavesson/env  (0600, 1 key)
  ✗ mcp: rust-analyzer   initialize timed out after 5s
                          fix: cavesson mcp test rust-analyzer
  ✓ sqlite        integrity ok, 41 sessions, 12 MB
  ✓ redaction     self-test passed
3 passed · 1 failed → exit 1
```

Every ✗ line ends with the exact fix command (PR-RSK-5).

### 4.6 `stats` output (PR-REQ-2)

```
cavesson stats --since 30d --by model
  model              tokens in/out    calls   est. cost
  claude-sonnet      412k / 58k       143     $4.19
  mock               12k / 1k         21      $0.00
  total                             164     $4.19 (estimate from recorded tokens)
```

The word "estimate" is always rendered next to cost (PR-RSK-4).

## 5. Visual tokens

Both for the terminal (ANSI/256) and for the web prototype and GUI. Names are
semantic; mapping to concrete colors happens per surface.

| Token | Meaning | Never used for |
|---|---|---|
| `accent` | brand, session identity | errors |
| `ok` | tool success, doctor ✓ | warnings |
| `warn` | budget near cap, queued state | failures |
| `danger` | denied tools, FAIL, exit ≥ 4 | informational highlights |
| `muted` | provisional/streaming text, redaction markers | anything the user must read |
| `boundary` | status line: mode, jail root | body content |

Rules: color is never the only signal — every state has a text marker
(`✓ ✗ ▶ ◆ ▮ ?`). Redaction markers are styled but never expandable
(UX-2). Diff display reuses the existing `apply_patch` hunk format verbatim —
no re-rendering (single source of truth).

## 6. States every surface must render

| State | Rendering rule |
|---|---|
| Idle / waiting for approval | approval prompt is the focus; status line dimmed |
| Streaming | provisional marker (UX-3); no approval prompt mid-stream |
| Tool running | spinner + elapsed; Ctrl-C affordance hint after 5 s |
| Truncated output | `… +N KB clipped` banner, never silent (UX-5) |
| Budget warning / exceeded | amber / red line + exit 4 meaning at RunEnd |
| Cancelled | exit 3 + what completed (from the idempotency journal) |
| Replay mismatch | exit 6 + first divergent event id and hash pair |
| Imported session | persistent `imported, read-only` badge; replay affordance hidden, not disabled-grey (UX-5 honesty) |

## 7. Accessibility and locale

- Keyboard-only operation is the baseline; every action has a key binding
  documented in `--help` and in the TUI help overlay.
- ANSI output degrades gracefully: `NO_COLOR` and non-TTY are respected
  (plain text, same markers, no escapes).
- Text is English-first (PR-REQ-11); layout must not assume LTR for the GUI
  prototype (the web mockup ships an RTL toggle to keep the promise honest).
- Contrast: terminal palettes are chosen for ≥ 4.5:1 on common dark themes.

## 8. Traceability

| Area | Owner | IDs |
|---|---|---|
| Product principles behind each UX rule | `docs/PRD-2.0.md` §4 | PR-PRI-1..8 → UX-1..7 |
| Behavior flows behind each surface | `docs/FSD.md` §9 | PR-REQ-1..11 → FSD 9.1..9.8 |
| Measurable rules for the states in §6 | `docs/TRD.md` §2.7 | TR-2.1..TR-2.11 |
| Structure of the surfaces above | `docs/SDD.md` §10 | planned modules per feature |
| Event vocabulary rendering | `docs/FSD.md` | UiEvent kinds |
| Exit-code table | `docs/PRD.md` v1.6 §3.4 | §4, §6 above |
| Working prototype | `ui/index.html`, `ui/styles.css`, `ui/app.js` | no build, no deps, no network |

When this document and an owner disagree, the owner wins and this document is
corrected in the same change.
