//! The one chat machine every front-end runs on: `ChatOptions`, slash-command
//! parsing and execution, episode execution, approvals and the SQLite-backed
//! session all live here, so the line REPL (`cavesson chat`, see [`crate::chat`]),
//! the full-screen TUI (`cavesson tui`) and the desktop GUI (`gui/`, FLTK)
//! behave identically and a session can be resumed in any of them.
//!
//! Two layers live in this file:
//!
//! 1. **The shared chat layer** (`ChatOptions`, `SessionApprover`, slash-command
//!    parsing/execution, `run_episode`) — behaviour that must not differ between
//!    front-ends, including what the user sees after a prompt or a `/command`.
//! 2. **[`Engine`]** — the UI-agnostic driver for the full-screen TUI and the
//!    desktop GUI. It owns the [`Agent`] and one chat session; front-ends only
//!    call [`Engine::submit`] with what the user typed (prompts *and* `/commands`),
//!    [`Engine::cancel`] / [`Engine::resolve_approval`], and render the [`UiEvent`]s
//!    delivered to their [`EventSink`]. `Engine` never touches a terminal, so it
//!    works under raw mode and inside a webview process.

use crate::agent::{
    Agent, ApprovalDecision, ApprovalRequest, Approver, AutoApprover, CancelHandle, DenyApprover,
    EventSink, Ui,
};
use crate::config::{self, CliOverrides};
use crate::error::{HarnessError, Result};
use crate::llm::{ChatMessage, Role, Usage};
use crate::memory::WorkingContext;
use crate::observe;
use crate::replay;
use crate::security::{ApprovalMode, SecretRedactor};
use crate::store::{SessionRecord, Store};
use crate::tools::BoxFuture;
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// Everything a front-end needs to draw the conversation. Serialised as
/// `{"type": "...", ...}` for the GUI.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiEvent {
    /// Informational line (slash-command output, notices).
    Log {
        message: String,
    },
    /// Streaming assistant text.
    Delta {
        text: String,
    },
    /// The current assistant message is complete.
    EndText,
    Turn {
        turn: u32,
        max_turns: u32,
    },
    ToolStarted {
        name: String,
        summary: String,
    },
    ToolFinished {
        name: String,
        ok: bool,
        ms: u64,
        detail: String,
    },
    /// Low-level metrics (`llm.response`, ...). Safe to ignore.
    Metrics {
        kind: String,
        data: serde_json::Value,
    },
    /// The episode stopped with an error.
    Failed {
        code: i32,
        message: String,
    },
    Cancelled,
    /// Session / usage snapshot (sent after every command and episode).
    Session {
        info: EngineInfo,
    },
    EpisodeStarted {
        prompt: String,
    },
    EpisodeFinished {
        status: String,
        exit_code: i32,
        turns: u32,
        final_answer: Option<String>,
        usage: Usage,
    },
    /// A tool needs the user's approval; answer with [`Engine::resolve_approval`].
    Approval {
        id: u64,
        tool: String,
        summary: String,
        mode: String,
        ambiguous: bool,
    },
    /// The user typed `/exit`.
    ExitRequested,
}

/// Snapshot of the active session.
#[derive(Debug, Clone, Serialize)]
pub struct EngineInfo {
    pub session_id: String,
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub repo_root: String,
    pub busy: bool,
    pub turns: u32,
    pub max_turns: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

/// One message of the stored conversation (used to redraw a resumed session).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryItem {
    /// `user` | `assistant` | `tool_call` | `tool`
    pub role: String,
    pub text: String,
}

// ---------------------------------------------------------------------------
// Approvals: the UI-agnostic decision channel used by the TUI and the GUI
// (`ApprovalChoice`, `ChannelApprover`).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalChoice {
    /// Allow this call.
    Approve,
    /// Allow this tool for the rest of the session.
    Always,
    Deny,
}

impl ApprovalChoice {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "approve" | "y" | "yes" | "once" => Some(Self::Approve),
            "always" | "a" | "all" => Some(Self::Always),
            "deny" | "n" | "no" => Some(Self::Deny),
            _ => None,
        }
    }
}

/// Approver that asks the front-end through a [`UiEvent::Approval`] and waits
/// for [`Engine::resolve_approval`].
struct ChannelApprover {
    sink: EventSink,
    pending: Mutex<HashMap<u64, oneshot::Sender<ApprovalChoice>>>,
    always: Mutex<HashSet<String>>,
    next_id: AtomicU64,
}

impl ChannelApprover {
    fn new(sink: EventSink) -> Self {
        Self {
            sink,
            pending: Mutex::new(HashMap::new()),
            always: Mutex::new(HashSet::new()),
            next_id: AtomicU64::new(1),
        }
    }

    fn resolve(&self, id: u64, choice: ApprovalChoice) -> bool {
        let tx = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        match tx {
            Some(tx) => tx.send(choice).is_ok(),
            None => false,
        }
    }

    /// Deny everything that is waiting (used on cancel / shutdown).
    fn deny_all(&self) {
        let drained: Vec<_> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect();
        for (_, tx) in drained {
            let _ = tx.send(ApprovalChoice::Deny);
        }
    }
}

impl Approver for ChannelApprover {
    fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            if self
                .always
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&req.tool)
            {
                return ApprovalDecision::Approved;
            }
            let id = self.next_id.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = oneshot::channel();
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, tx);
            (self.sink)(UiEvent::Approval {
                id,
                tool: req.tool.clone(),
                summary: req.summary.clone(),
                mode: req.mode.clone(),
                ambiguous: req.ambiguous_after_crash,
            });
            match rx.await {
                Ok(ApprovalChoice::Approve) => ApprovalDecision::Approved,
                Ok(ApprovalChoice::Always) => {
                    self.always
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(req.tool.clone());
                    ApprovalDecision::Approved
                }
                Ok(ApprovalChoice::Deny) | Err(_) => ApprovalDecision::Denied,
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Approver for the line REPL: `y` = approve once, `a` = always (this session),
// `n` = deny. The TUI/GUI use `ChannelApprover` above instead.
// ---------------------------------------------------------------------------

/// Approval prompt for interactive chat with a per-session "always allow"
/// allowlist per tool name.
pub struct SessionApprover {
    always: Arc<Mutex<HashSet<String>>>,
}

impl SessionApprover {
    pub fn new() -> Self {
        Self {
            always: Arc::new(Mutex::new(HashSet::new())),
        }
    }
}

impl Default for SessionApprover {
    fn default() -> Self {
        Self::new()
    }
}

impl Approver for SessionApprover {
    fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            if self
                .always
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&req.tool)
            {
                return ApprovalDecision::Approved;
            }
            let prompt = format!(
                "[?] Approve {}? (mode: {})\n    {}\n    [y] approve · [a] always allow `{}` this session · [n] deny: ",
                req.tool, req.mode, req.summary, req.tool
            );
            let tool = req.tool.clone();
            let always = self.always.clone();
            tokio::task::spawn_blocking(move || {
                use std::io::Write;
                print!("{}", prompt);
                let _ = std::io::stdout().flush();
                if !std::io::stdin().is_terminal() {
                    return ApprovalDecision::Denied;
                }
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_err() {
                    return ApprovalDecision::Denied;
                }
                match line.trim().to_ascii_lowercase().as_str() {
                    "y" | "yes" => ApprovalDecision::Approved,
                    "a" | "always" | "all" => {
                        always
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(tool);
                        ApprovalDecision::Approved
                    }
                    _ => ApprovalDecision::Denied,
                }
            })
            .await
            .unwrap_or(ApprovalDecision::Denied)
        })
    }
}

// ---------------------------------------------------------------------------
// Chat layer shared by every front-end: options, slash commands, episodes.
// The line REPL (`crate::chat`) and `Engine` (TUI/GUI) both go through here, so
// behaviour — including user-visible output — cannot drift between them.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ChatOptions {
    pub session: Option<String>,
    pub continue_last: bool,
    pub json: bool,
    pub max_turns: Option<u32>,
    pub approve_pending: bool,
    pub mode: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub timeout: Option<u64>,
}

/// Choose the approver for a line REPL run (the TUI and GUI always use their
/// channel approver instead): yolo / `--approve-pending` auto-approves, an
/// interactive terminal gets the per-session prompter, everything else denies.
pub(crate) fn pick_chat_approver(
    mode: ApprovalMode,
    approve_pending: bool,
    interactive: bool,
    json: bool,
) -> Arc<dyn Approver> {
    if mode == ApprovalMode::Yolo || approve_pending {
        return Arc::new(AutoApprover);
    }
    if interactive && !json {
        Arc::new(SessionApprover::new())
    } else {
        Arc::new(DenyApprover {
            reason: "non-interactive".into(),
        })
    }
}

// ---------------------------------------------------------------------------
// Slash commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Exit,
    New,
    Session,
    Sessions,
    Resume(String),
    Mode(Option<String>),
    Model(Option<String>),
    Cost,
    Context,
    Compact,
    Config,
    Mcp,
    Replay(String),
    Export(Option<String>),
    Unknown(String),
}

/// Parse a single-line slash command. Returns `None` when the input is not a
/// slash command (e.g. a prompt that merely starts with a path like
/// `/etc/passwd ...`, or a multi-line prompt).
pub fn parse_slash(input: &str) -> Option<SlashCommand> {
    let t = input.trim();
    if !t.starts_with('/') || t.contains('\n') {
        return None;
    }
    let body = &t[1..];
    let mut parts = body.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    if cmd.is_empty() || !(cmd == "?" || cmd.chars().all(|c| c.is_ascii_alphanumeric())) {
        return None;
    }
    let arg = parts
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(match cmd.to_ascii_lowercase().as_str() {
        "help" | "?" => SlashCommand::Help,
        "exit" | "quit" | "q" => SlashCommand::Exit,
        "new" | "clear" => SlashCommand::New,
        "session" => SlashCommand::Session,
        "sessions" => SlashCommand::Sessions,
        "resume" => match arg {
            Some(id) => SlashCommand::Resume(id),
            None => SlashCommand::Unknown("/resume requires a session id".into()),
        },
        "mode" => SlashCommand::Mode(arg),
        "model" => SlashCommand::Model(arg),
        "cost" => SlashCommand::Cost,
        "context" => SlashCommand::Context,
        "compact" => SlashCommand::Compact,
        "config" => SlashCommand::Config,
        "mcp" => SlashCommand::Mcp,
        "replay" => match arg {
            Some(id) => SlashCommand::Replay(id),
            None => SlashCommand::Unknown("/replay requires a session id".into()),
        },
        "export" => SlashCommand::Export(arg),
        other => SlashCommand::Unknown(other.to_string()),
    })
}

pub enum SlashAction {
    Continue,
    Exit,
}

fn help_text() -> String {
    [
        "Interactive commands:",
        "  /help                      show this help",
        "  /exit, /quit               finalize the session and exit",
        "  /new, /clear               start a new chat session",
        "  /session                   show the active session",
        "  /sessions                  list stored sessions",
        "  /resume <id>               switch to another chat session",
        "  /mode [safe|trusted|yolo]  show or change the approval mode",
        "  /model [name]              show or change the model",
        "  /cost                      show token usage and cost",
        "  /context                   show context size / compaction state",
        "  /compact                   compact the conversation history now",
        "  /config                    show the effective configuration (redacted)",
        "  /mcp                       list allowlisted MCP servers",
        "  /replay <id>               replay a session offline and verify hashes",
        "  /export [path]             export this session's transcript (markdown)",
        "Input:",
        "  Enter                      send prompt",
        "  Ctrl+J                     insert a newline (multi-line prompt)",
        "  Ctrl+C                     clear the prompt / cancel the active turn",
        "  Ctrl+D                     exit on an empty prompt",
    ]
    .join("\n")
}

fn say(agent: &Agent, msg: &str) {
    agent.ui.line(msg);
}

#[allow(clippy::too_many_arguments)]
pub fn handle_slash(
    cmd: SlashCommand,
    agent: &mut Agent,
    session_id: &mut String,
    opts: &ChatOptions,
    interactive: bool,
    root: &Path,
    session_max_turns: u32,
) -> Result<SlashAction> {
    match cmd {
        SlashCommand::Help => {
            say(agent, &help_text());
        }
        SlashCommand::Exit => return Ok(SlashAction::Exit),
        SlashCommand::New => {
            let old = session_id.clone();
            agent.close_chat_session(&old)?;
            let new_id = agent.open_chat_session(None, false, session_max_turns)?;
            *session_id = new_id;
            say(
                agent,
                &format!("[new] session {} (previous {} closed)", session_id, old),
            );
        }
        SlashCommand::Session => {
            let s = agent.store.get_session(session_id)?.ok_or_else(|| {
                HarnessError::Usage(format!("session '{}' not found", session_id))
            })?;
            say(
                agent,
                &format!(
                    "session {} · kind={} · status={} · mode={} · provider={} · model={}",
                    s.session_id,
                    s.kind,
                    s.status,
                    s.mode,
                    s.provider.clone().unwrap_or_default(),
                    s.model.clone().unwrap_or_default()
                ),
            );
            say(
                agent,
                &format!(
                    "repo {} · turns={} · tokens in/out={}/{} · cost=${:.4}",
                    s.repo_root, s.turn, s.input_tokens, s.output_tokens, s.cost_usd
                ),
            );
            if !s.prompt.is_empty() {
                say(
                    agent,
                    &format!("first prompt: {}", truncate_str(&s.prompt, 200)),
                );
            }
        }
        SlashCommand::Sessions => {
            let sessions = agent.store.list_sessions()?;
            if sessions.is_empty() {
                say(agent, "no sessions recorded");
            } else {
                say(
                    agent,
                    "SESSION              KIND     STATUS          TURN  UPDATED     PROMPT",
                );
                for s in sessions.iter().take(20) {
                    say(
                        agent,
                        &format!(
                            "{:<20} {:<8} {:<15} {:>4}  {:<11} {}",
                            s.session_id,
                            s.kind,
                            s.status,
                            s.turn,
                            s.updated_at.chars().take(10).collect::<String>(),
                            truncate_str(&s.prompt.replace('\n', " "), 50)
                        ),
                    );
                }
            }
        }
        SlashCommand::Resume(id) => {
            let new_id = agent.open_chat_session(Some(&id), false, session_max_turns)?;
            *session_id = new_id;
            say(
                agent,
                &format!("[resume] switched to session {}", session_id),
            );
        }
        SlashCommand::Mode(arg) => match arg {
            None => {
                say(
                    agent,
                    &format!(
                        "mode: {} (usage: /mode safe|trusted|yolo)",
                        agent.config.mode
                    ),
                );
            }
            Some(m) => {
                let mode: ApprovalMode = m.parse()?;
                agent.set_mode(mode);
                // Front-ends with an event sink (TUI / GUI) keep their own
                // approver; only the line REPL swaps it.
                if agent.ui.sink.is_none() {
                    let ap =
                        pick_chat_approver(mode, opts.approve_pending, interactive, agent.ui.json);
                    agent.set_approver(ap);
                }
                say(agent, &format!("mode → {}", agent.config.mode));
            }
        },
        SlashCommand::Model(arg) => match arg {
            None => {
                say(
                    agent,
                    &format!(
                        "model: {} (provider {}) (usage: /model <name>)",
                        agent.router.primary().model(),
                        agent.router.primary().kind()
                    ),
                );
            }
            Some(m) => {
                agent.set_model(&m);
                say(
                    agent,
                    &format!(
                        "model → {} (provider {})",
                        agent.router.primary().model(),
                        agent.router.primary().kind()
                    ),
                );
            }
        },
        SlashCommand::Cost => {
            let u = agent.router.usage();
            say(
                agent,
                &format!(
                    "usage: requests={} input_tokens={} output_tokens={} cost=${:.4} retries={} fallbacks={}",
                    u.requests, u.input_tokens, u.output_tokens, u.cost_usd, u.retries, u.fallbacks
                ),
            );
        }
        SlashCommand::Context => match agent.store.latest_checkpoint(session_id)? {
            Some(cp) => {
                let messages: Vec<ChatMessage> = cp
                    .snapshot
                    .get("history")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let budget = agent.config.effective_context_tokens();
                let mut ctx = WorkingContext::new(
                    String::new(),
                    budget,
                    agent.config.context.compaction_threshold,
                );
                ctx.messages = messages;
                let est = ctx.estimate_tokens();
                let episode = cp
                    .snapshot
                    .get("episode")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                say(
                    agent,
                    &format!(
                        "context: {} messages · ~{} tokens / {} budget ({:.0}%) · episode {} · compaction threshold {:.0}%",
                        ctx.messages.len(),
                        est,
                        budget,
                        (est as f64 / budget.max(1) as f64) * 100.0,
                        episode,
                        agent.config.context.compaction_threshold * 100.0
                    ),
                );
            }
            None => say(agent, "context: no conversation yet"),
        },
        SlashCommand::Compact => {
            if agent.store.latest_checkpoint(session_id)?.is_none() {
                say(agent, "context: no conversation yet — nothing to compact");
            } else {
                let (before, after) = agent.force_compact(session_id)?;
                if before == after {
                    say(
                        agent,
                        &format!("[context] nothing to compact ({} messages)", before),
                    );
                } else {
                    say(
                        agent,
                        &format!("[context] compacted {} -> {} messages", before, after),
                    );
                }
            }
        }
        SlashCommand::Config => {
            let redactor = SecretRedactor::new();
            let v = serde_json::to_value(&agent.config)?;
            let msg = serde_json::to_string_pretty(&redactor.redact_json(&v))?;
            say(agent, &msg);
        }
        SlashCommand::Mcp => {
            if agent.config.mcp.servers.is_empty() {
                say(agent, "no MCP servers configured (allowlist is empty)");
            } else {
                for s in &agent.config.mcp.servers {
                    say(
                        agent,
                        &format!(
                            "{:<20} {:<6} {:<30} timeout={}ms",
                            s.name, s.transport, s.command, s.timeout_ms
                        ),
                    );
                }
            }
        }
        SlashCommand::Replay(id) => {
            let report = replay::replay_mock(&agent.store, &id, true)?;
            say(agent, &report.summary());
            for d in &report.diffs {
                say(agent, &format!("DIFF: {}", d));
            }
        }
        SlashCommand::Export(arg) => {
            let session = agent.store.get_session(session_id)?.ok_or_else(|| {
                HarnessError::Usage(format!("session '{}' not found", session_id))
            })?;
            let messages: Vec<ChatMessage> = agent
                .store
                .latest_checkpoint(session_id)?
                .and_then(|c| {
                    c.snapshot
                        .get("history")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                })
                .unwrap_or_default();
            let mut out = String::new();
            out.push_str(&format!(
                "# cavesson chat transcript — session {}\nrepo: {}\n\n",
                session.session_id, session.repo_root
            ));
            for m in &messages {
                match m.role {
                    Role::System => {}
                    Role::User => out.push_str(&format!(
                        "## user\n\n{}\n\n",
                        m.content.clone().unwrap_or_default()
                    )),
                    Role::Assistant => {
                        if let Some(c) = &m.content {
                            if !c.trim().is_empty() {
                                out.push_str(&format!("## assistant\n\n{}\n\n", c));
                            }
                        }
                        for tc in &m.tool_calls {
                            out.push_str(&format!(
                                "### tool_call {} ({})\n\n```json\n{}\n```\n\n",
                                tc.name, tc.id, tc.arguments
                            ));
                        }
                    }
                    Role::Tool => out.push_str(&format!(
                        "### tool result ({})\n\n```\n{}\n```\n\n",
                        m.tool_call_id.clone().unwrap_or_default(),
                        truncate_str(m.content.as_deref().unwrap_or(""), 4000)
                    )),
                }
            }
            let redacted = agent.redactor.redact(&out);
            let path = match arg {
                Some(p) => {
                    let p = PathBuf::from(p);
                    if p.is_absolute() {
                        p
                    } else {
                        root.join(p)
                    }
                }
                None => root.join(format!("transcript-{}.md", session_id)),
            };
            std::fs::write(&path, redacted)?;
            say(agent, &format!("transcript written to {}", path.display()));
        }
        SlashCommand::Unknown(cmd) => {
            say(
                agent,
                &format!(
                    "unknown command '{}' — type /help for the list of commands",
                    cmd.trim_start_matches('/')
                ),
            );
        }
    }
    Ok(SlashAction::Continue)
}

/// Truncate `s` to at most `n` characters, appending an ellipsis when cut.
pub fn truncate_str(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n).collect();
        out.push('…');
        out
    }
}

// ---------------------------------------------------------------------------
// Episode execution — the single episode path used by every front-end
// ---------------------------------------------------------------------------

/// Run one user prompt as a single episode of an already-open session. This is
/// the *only* episode implementation shared by every front-end; [`Engine`] adds
/// its own event stream around it for TUI/GUI, while the line REPL prints the
/// standard CLI footer (or the `chat.episode_finished` / `chat.episode_failed`
/// JSONL events in JSON mode).
pub async fn run_episode(
    agent: &Agent,
    session_id: &str,
    prompt: &str,
    opts: &ChatOptions,
    active: &Arc<AtomicBool>,
    show_footer: bool,
) {
    let before_turn = agent
        .store
        .get_session(session_id)
        .ok()
        .flatten()
        .map(|s| s.turn)
        .unwrap_or(0);

    agent.cancel.reset();
    active.store(true, Ordering::SeqCst);
    let result = agent
        .continue_episode(session_id, prompt, opts.max_turns, opts.approve_pending)
        .await;
    active.store(false, Ordering::SeqCst);

    match result {
        Ok(outcome) => {
            let after_turn = agent
                .store
                .get_session(session_id)
                .ok()
                .flatten()
                .map(|s| s.turn)
                .unwrap_or(before_turn);
            let turns = after_turn.saturating_sub(before_turn);
            if agent.ui.json {
                println!(
                    "{}",
                    json!({
                        "event": "chat.episode_finished",
                        "session_id": outcome.session_id,
                        "status": outcome.status,
                        "exit_code": outcome.exit_code,
                        "turns": turns,
                        "turn": outcome.turn,
                    })
                );
            } else if show_footer {
                let usage = agent.router.usage();
                let ok = outcome.status == "completed";
                let status = if ok {
                    agent.ui.paint("1;32", "✓ Done")
                } else {
                    agent.ui.paint(
                        "1;31",
                        &format!("✗ {} (exit {})", outcome.status, outcome.exit_code),
                    )
                };
                let details = format!(
                    "{} turn(s) · {} in / {} out tokens · ${:.4} · {}",
                    turns,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cost_usd,
                    outcome.session_id
                );
                println!("\n{}  {}\n", status, agent.ui.paint("2", &details));
            }
        }
        Err(e) => {
            let _ = agent
                .store
                .update_session_status(session_id, "awaiting_input");
            eprintln!("error: {}", e);
            if agent.ui.json {
                println!(
                    "{}",
                    json!({
                        "event": "chat.episode_failed",
                        "session_id": session_id,
                        "error": e.to_string(),
                    })
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Meta {
    session_id: String,
    mode: String,
    provider: String,
    model: String,
}

pub struct Engine {
    agent: tokio::sync::Mutex<Agent>,
    store: Arc<Store>,
    cancel: CancelHandle,
    ui: Ui,
    approver: Arc<ChannelApprover>,
    opts: ChatOptions,
    root: PathBuf,
    repo_hash: String,
    max_turns: u32,
    busy: AtomicBool,
    meta: Mutex<Meta>,
    /// Runtime the engine was started on, so `submit` also works when called
    /// from a thread that is not inside a tokio context (e.g. a GUI callback).
    rt: tokio::runtime::Handle,
}

/// Clears the busy flag (and tells the UI) even if the task panics.
struct BusyGuard(Arc<Engine>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::SeqCst);
        self.0.emit_session();
    }
}

impl Engine {
    /// Load the config, build the agent and open (or continue) a chat session.
    pub async fn start(root: PathBuf, opts: ChatOptions, sink: EventSink) -> Result<Arc<Engine>> {
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let overrides = CliOverrides {
            mode: opts.mode.clone(),
            provider: opts.provider.clone(),
            model: opts.model.clone(),
            base_url: opts.base_url.clone(),
            timeout_ms: opts.timeout,
            max_turns: opts.max_turns,
        };
        let cfg = config::load(&root, &overrides)?.config;
        observe::init(&root, &cfg);

        let approver = Arc::new(ChannelApprover::new(sink.clone()));
        // `--approve-pending` auto-approves; otherwise ask the front-end. The
        // channel approver is used in every mode so `/mode safe` keeps working
        // after starting in yolo.
        let dyn_approver: Arc<dyn Approver> = if opts.approve_pending {
            Arc::new(AutoApprover)
        } else {
            approver.clone()
        };

        let agent = Agent::build(
            &root,
            cfg,
            dyn_approver,
            CancellationToken::new(),
            Ui::with_sink(sink.clone()),
        )
        .await?;
        let max_turns = opts.max_turns.unwrap_or(agent.config.max_turns);
        let session_id =
            agent.open_chat_session(opts.session.as_deref(), opts.continue_last, max_turns)?;
        let meta = Meta {
            session_id,
            mode: agent.config.mode.to_string(),
            provider: agent.router.primary().kind().to_string(),
            model: agent.router.primary().model().to_string(),
        };
        let engine = Arc::new(Engine {
            store: agent.store.clone(),
            cancel: agent.cancel.clone(),
            ui: agent.ui.clone(),
            repo_hash: agent.repo_hash.clone(),
            agent: tokio::sync::Mutex::new(agent),
            approver,
            opts,
            root,
            max_turns,
            busy: AtomicBool::new(false),
            meta: Mutex::new(meta),
            rt: tokio::runtime::Handle::current(),
        });
        engine.emit_session();
        Ok(engine)
    }

    // ---- state -------------------------------------------------------------

    pub fn session_id(&self) -> String {
        self.meta().session_id
    }

    fn meta(&self) -> Meta {
        self.meta.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn info(&self) -> EngineInfo {
        let meta = self.meta();
        let rec = self.store.get_session(&meta.session_id).ok().flatten();
        EngineInfo {
            session_id: meta.session_id,
            mode: meta.mode,
            provider: meta.provider,
            model: meta.model,
            repo_root: self.root.display().to_string(),
            busy: self.is_busy(),
            turns: rec.as_ref().map(|r| r.turn).unwrap_or(0),
            max_turns: self.max_turns,
            input_tokens: rec.as_ref().map(|r| r.input_tokens).unwrap_or(0),
            output_tokens: rec.as_ref().map(|r| r.output_tokens).unwrap_or(0),
            cost_usd: rec.as_ref().map(|r| r.cost_usd).unwrap_or(0.0),
        }
    }

    fn emit_session(&self) {
        self.ui.emit(UiEvent::Session { info: self.info() });
    }

    /// Chat sessions of this repository, newest first.
    pub fn sessions(&self) -> Vec<SessionRecord> {
        self.store
            .list_sessions()
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.repo_hash == self.repo_hash && s.kind == "chat")
            .collect()
    }

    /// Stored conversation of the active session (for redrawing on resume).
    pub fn history(&self) -> Vec<HistoryItem> {
        let sid = self.session_id();
        let messages: Vec<ChatMessage> = self
            .store
            .latest_checkpoint(&sid)
            .ok()
            .flatten()
            .and_then(|c| {
                c.snapshot
                    .get("history")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
            })
            .unwrap_or_default();
        let mut out = Vec::new();
        for m in &messages {
            match m.role {
                Role::System => {}
                Role::User => {
                    let t = m.content.clone().unwrap_or_default();
                    // Harness-injected nudges are not something the user typed.
                    if !t.starts_with("[harness]") {
                        out.push(HistoryItem {
                            role: "user".into(),
                            text: t,
                        });
                    }
                }
                Role::Assistant => {
                    if let Some(c) = &m.content {
                        if !c.trim().is_empty() {
                            out.push(HistoryItem {
                                role: "assistant".into(),
                                text: c.clone(),
                            });
                        }
                    }
                    for tc in &m.tool_calls {
                        out.push(HistoryItem {
                            role: "tool_call".into(),
                            text: format!(
                                "{}  {}",
                                tc.name,
                                crate::agent::summarize_args(&tc.name, &tc.arguments)
                            ),
                        });
                    }
                }
                Role::Tool => {}
            }
        }
        out
    }

    // ---- commands ----------------------------------------------------------

    /// Run a prompt or a `/command`. Returns immediately; progress arrives as
    /// [`UiEvent`]s. While another request is running this only posts a notice.
    pub fn submit(self: &Arc<Self>, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            self.ui.emit(UiEvent::Log {
                message: "the agent is busy — wait for it to finish or cancel it".into(),
            });
            return;
        }
        let guard = BusyGuard(self.clone());
        let this = self.clone();
        self.emit_session(); // lets front-ends show the busy state immediately
        self.rt.spawn(async move {
            let _guard = guard;
            this.process(text).await;
        });
    }

    /// Cancel the running episode (if any) and deny pending approvals.
    pub fn cancel(&self) {
        self.approver.deny_all();
        if self.is_busy() {
            self.cancel.cancel();
        }
    }

    /// Answer a [`UiEvent::Approval`]. Returns `false` for an unknown id.
    pub fn resolve_approval(&self, id: u64, choice: ApprovalChoice) -> bool {
        self.approver.resolve(id, choice)
    }

    /// Finalize the session; returns a plain-text summary to print on exit.
    pub async fn close(&self) -> String {
        self.cancel();
        if let Ok(agent) = tokio::time::timeout(Duration::from_secs(5), self.agent.lock()).await {
            let _ = agent.close_chat_session(&self.session_id());
        }
        self.exit_summary()
    }

    /// Multi-line, colour-free summary of the active session.
    pub fn exit_summary(&self) -> String {
        let sid = self.session_id();
        let mut out = String::from("\n━━ Session closed ━━\n");
        out.push_str(&format!("  Session   {}\n", sid));
        if let Ok(Some(s)) = self.store.get_session(&sid) {
            out.push_str(&format!(
                "  Usage     {} turn(s) · {} in / {} out tokens · ${:.4}\n",
                s.turn, s.input_tokens, s.output_tokens, s.cost_usd
            ));
            out.push_str(&format!("  Repo      {}\n", s.repo_root));
            if !s.prompt.trim().is_empty() {
                let p = s.prompt.replace('\n', " ");
                let p: String = if p.chars().count() > 80 {
                    p.chars().take(80).chain(std::iter::once('…')).collect()
                } else {
                    p
                };
                out.push_str(&format!("  Prompt    {}\n", p));
            }
        }
        out.push_str(&format!("  Resume    cavesson chat --session {}\n", sid));
        out
    }

    // ---- internals ---------------------------------------------------------

    async fn process(&self, text: String) {
        // Slash commands (single line).
        if !text.contains('\n') {
            if let Some(cmd) = parse_slash(&text) {
                let mut agent = self.agent.lock().await;
                let mut sid = self.session_id();
                let res = handle_slash(
                    cmd,
                    &mut agent,
                    &mut sid,
                    &self.opts,
                    true,
                    &self.root,
                    self.max_turns,
                );
                {
                    let mut m = self.meta.lock().unwrap_or_else(|e| e.into_inner());
                    m.session_id = sid;
                    m.mode = agent.config.mode.to_string();
                    m.provider = agent.router.primary().kind().to_string();
                    m.model = agent.router.primary().model().to_string();
                }
                match res {
                    Ok(SlashAction::Continue) => {}
                    Ok(SlashAction::Exit) => self.ui.emit(UiEvent::ExitRequested),
                    Err(e) => self.ui.emit(UiEvent::Log {
                        message: format!("error: {}", e),
                    }),
                }
                return;
            }
        }

        // A normal prompt = one episode.
        let agent = self.agent.lock().await;
        let sid = self.session_id();
        let before = self
            .store
            .get_session(&sid)
            .ok()
            .flatten()
            .map(|s| s.turn)
            .unwrap_or(0);
        agent.cancel.reset();
        self.ui.emit(UiEvent::EpisodeStarted {
            prompt: text.clone(),
        });
        let result = agent
            .continue_episode(&sid, &text, self.opts.max_turns, self.opts.approve_pending)
            .await;
        let usage = agent.router.usage();
        let after = self
            .store
            .get_session(&sid)
            .ok()
            .flatten()
            .map(|s| s.turn)
            .unwrap_or(before);
        let turns = after.saturating_sub(before);
        match result {
            Ok(o) => self.ui.emit(UiEvent::EpisodeFinished {
                status: o.status,
                exit_code: o.exit_code,
                turns,
                final_answer: o.final_answer,
                usage,
            }),
            Err(e) => {
                let _ = self.store.update_session_status(&sid, "awaiting_input");
                self.ui.emit(UiEvent::Failed {
                    code: e.exit_code(),
                    message: e.to_string(),
                });
                self.ui.emit(UiEvent::EpisodeFinished {
                    status: "error".into(),
                    exit_code: e.exit_code(),
                    turns,
                    final_answer: None,
                    usage,
                });
            }
        }
    }
}

/// Everything a front-end needs to draw its first screen.
#[derive(Debug, Clone, Serialize)]
pub struct Boot {
    pub info: EngineInfo,
    pub history: Vec<HistoryItem>,
    pub sessions: Vec<SessionRecord>,
    /// Slash commands as `(command, description)` for completion menus.
    pub commands: Vec<(String, String)>,
}

impl Engine {
    pub fn boot(&self) -> Boot {
        Boot {
            info: self.info(),
            history: self.history(),
            sessions: self.sessions(),
            commands: SLASH_COMMANDS
                .iter()
                .map(|(c, d)| (c.to_string(), d.to_string()))
                .collect(),
        }
    }
}

/// Slash commands offered by completion menus (TUI and GUI).
pub const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/help", "show commands"),
    ("/session", "show the active session"),
    ("/sessions", "list stored sessions"),
    ("/resume ", "switch to another chat session"),
    ("/new", "start a new chat session"),
    ("/mode ", "show or change approval mode"),
    ("/model ", "show or change the model"),
    ("/cost", "token usage and cost"),
    ("/context", "context size"),
    ("/compact", "compact history now"),
    ("/config", "effective configuration"),
    ("/mcp", "allowlisted MCP servers"),
    ("/replay ", "replay a session offline"),
    ("/export", "export transcript (markdown)"),
    ("/exit", "close the session and quit"),
];

/// Parse the command line of a GUI launch:
/// `[PATH] [--repo PATH] [--session ID] [--continue] [--mode M] [--provider P]
/// [--model M] [--base-url U] [--max-turns N] [--timeout MS] [--approve-pending]`.
pub fn parse_launch_args<I>(
    args: I,
    default_root: PathBuf,
) -> std::result::Result<(PathBuf, ChatOptions), String>
where
    I: IntoIterator<Item = String>,
{
    let mut root = default_root;
    let mut o = ChatOptions::default();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut value = |name: &str| -> std::result::Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or_else(|| format!("{} needs a value", name))
        };
        match flag.as_str() {
            "--repo" | "-C" => root = PathBuf::from(value("--repo")?),
            "--session" => o.session = Some(value("--session")?),
            "--mode" => o.mode = Some(value("--mode")?),
            "--provider" => o.provider = Some(value("--provider")?),
            "--model" => o.model = Some(value("--model")?),
            "--base-url" => o.base_url = Some(value("--base-url")?),
            "--max-turns" => {
                o.max_turns = Some(
                    value("--max-turns")?
                        .parse()
                        .map_err(|_| "--max-turns must be a number".to_string())?,
                )
            }
            "--timeout" => {
                o.timeout = Some(
                    value("--timeout")?
                        .parse()
                        .map_err(|_| "--timeout must be a number".to_string())?,
                )
            }
            "--continue" | "--continue-last" | "--resume-last" => o.continue_last = true,
            "--approve-pending" | "--yes" => o.approve_pending = true,
            f if f.starts_with('-') => return Err(format!("unknown option `{}`", f)),
            path => root = PathBuf::from(path),
        }
    }
    Ok((root, o))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn launch_args_are_parsed() {
        let (root, o) = parse_launch_args(
            args(&[
                "/work/repo",
                "--mode=yolo",
                "--model",
                "m1",
                "--max-turns",
                "7",
                "--continue",
                "--yes",
            ]),
            PathBuf::from("/default"),
        )
        .unwrap();
        assert_eq!(root, PathBuf::from("/work/repo"));
        assert_eq!(o.mode.as_deref(), Some("yolo"));
        assert_eq!(o.model.as_deref(), Some("m1"));
        assert_eq!(o.max_turns, Some(7));
        assert!(o.continue_last && o.approve_pending);

        let (root, _) = parse_launch_args(args(&[]), PathBuf::from("/default")).unwrap();
        assert_eq!(root, PathBuf::from("/default"));
        assert!(parse_launch_args(args(&["--bogus"]), PathBuf::new()).is_err());
        assert!(parse_launch_args(args(&["--model"]), PathBuf::new()).is_err());
        assert!(parse_launch_args(args(&["--max-turns", "x"]), PathBuf::new()).is_err());
    }

    #[test]
    fn approval_choice_parses_aliases() {
        assert_eq!(
            ApprovalChoice::parse("Approve"),
            Some(ApprovalChoice::Approve)
        );
        assert_eq!(ApprovalChoice::parse("y"), Some(ApprovalChoice::Approve));
        assert_eq!(
            ApprovalChoice::parse("always"),
            Some(ApprovalChoice::Always)
        );
        assert_eq!(ApprovalChoice::parse("no"), Some(ApprovalChoice::Deny));
        assert_eq!(ApprovalChoice::parse("maybe"), None);
    }

    #[test]
    fn events_serialize_with_a_type_tag() {
        let v = serde_json::to_value(UiEvent::ToolFinished {
            name: "read_file".into(),
            ok: false,
            ms: 3,
            detail: "x".into(),
        })
        .unwrap();
        assert_eq!(v["type"], "tool_finished");
        assert_eq!(v["ok"], false);
        assert_eq!(
            serde_json::to_value(UiEvent::EndText).unwrap()["type"],
            "end_text"
        );
    }

    #[test]
    fn parses_slash_commands() {
        assert_eq!(parse_slash("/help"), Some(SlashCommand::Help));
        assert_eq!(parse_slash("/?"), Some(SlashCommand::Help));
        assert_eq!(parse_slash("  /exit  "), Some(SlashCommand::Exit));
        assert_eq!(parse_slash("/quit"), Some(SlashCommand::Exit));
        assert_eq!(parse_slash("/new"), Some(SlashCommand::New));
        assert_eq!(parse_slash("/clear"), Some(SlashCommand::New));
        assert_eq!(
            parse_slash("/mode yolo"),
            Some(SlashCommand::Mode(Some("yolo".into())))
        );
        assert_eq!(parse_slash("/mode"), Some(SlashCommand::Mode(None)));
        assert_eq!(
            parse_slash("/model deepseek-flash"),
            Some(SlashCommand::Model(Some("deepseek-flash".into())))
        );
        assert_eq!(
            parse_slash("/resume ses_abc"),
            Some(SlashCommand::Resume("ses_abc".into()))
        );
        assert_eq!(
            parse_slash("/resume"),
            Some(SlashCommand::Unknown(
                "/resume requires a session id".into()
            ))
        );
        assert_eq!(parse_slash("/cost"), Some(SlashCommand::Cost));
        assert_eq!(parse_slash("/compact"), Some(SlashCommand::Compact));
        assert_eq!(
            parse_slash("/replay ses_1"),
            Some(SlashCommand::Replay("ses_1".into()))
        );
        assert_eq!(
            parse_slash("/export out.md"),
            Some(SlashCommand::Export(Some("out.md".into())))
        );
        assert_eq!(parse_slash("/export"), Some(SlashCommand::Export(None)));
        assert_eq!(
            parse_slash("/frobnicate"),
            Some(SlashCommand::Unknown("frobnicate".into()))
        );
    }

    #[test]
    fn non_slash_inputs_are_prompts() {
        assert_eq!(parse_slash("fix the failing test"), None);
        // Path-like first token is not a slash command.
        assert_eq!(parse_slash("/etc/hosts please read"), None);
        // Multi-line prompts are prompts, even if the first line looks like a command.
        assert_eq!(parse_slash("/help\nmore text"), None);
        assert_eq!(parse_slash("/"), None);
        assert_eq!(parse_slash(""), None);
    }

    #[test]
    fn unknown_mode_is_rejected() {
        assert!("bogus".parse::<ApprovalMode>().is_err());
        assert_eq!("yolo".parse::<ApprovalMode>().unwrap(), ApprovalMode::Yolo);
    }
}
