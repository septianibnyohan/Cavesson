//! Interactive chat REPL (`cavesson chat`): a persistent input loop where every
//! prompt is an *episode* of the same chat session.
//!
//! Highlights:
//! * Enter submits, **Ctrl+J inserts a newline** (Goose-style multi-line input),
//!   `backslash-enter` / `alt+enter` are available as fallbacks via
//!   `[interactive].newline_key`.
//! * Ctrl+C cancels the active episode (graceful checkpoint) instead of
//!   killing the REPL; a second Ctrl+C exits. Ctrl+D / `/exit` closes the
//!   session.
//! * Slash commands (`/help`, `/mode`, `/model`, `/cost`, `/compact`, ...).
//! * Non-TTY stdin is read line-by-line (one prompt per line) so the REPL can
//!   be scripted and integration-tested; `--json` emits JSONL events.

use crate::agent::{
    Agent, ApprovalDecision, ApprovalRequest, Approver, AutoApprover, CancelHandle, DenyApprover,
    Ui,
};
use crate::config::{self, CliOverrides, Config, InteractiveConfig};
use crate::error::{HarnessError, Result, EXIT_OK};
use crate::llm::{ChatMessage, Role};
use crate::memory::WorkingContext;
use crate::observe;
use crate::replay;
use crate::security::{ApprovalMode, SecretRedactor};
use crate::tools::BoxFuture;
use rustyline::error::ReadlineError;
use rustyline::{Cmd, DefaultEditor, EventHandler, KeyCode, KeyEvent, Modifiers};
use serde_json::json;
use std::collections::HashSet;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Options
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

// ---------------------------------------------------------------------------
// Approver: y = once, a = always (this session), n = deny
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

fn pick_chat_approver(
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

pub(crate) enum SlashAction {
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
pub(crate) fn handle_slash(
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

fn truncate_str(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n).collect();
        out.push('…');
        out
    }
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

enum InputResult {
    Line(String),
    Interrupted,
    Eof,
}

fn history_path(cfg: &InteractiveConfig, root: &Path) -> PathBuf {
    if cfg.history_file.trim().is_empty() {
        dirs::data_local_dir()
            .unwrap_or_else(|| root.join(".agent"))
            .join("cavesson")
            .join("history")
    } else {
        let p = PathBuf::from(&cfg.history_file);
        if p.is_absolute() {
            p
        } else {
            root.join(p)
        }
    }
}

fn build_editor(
    cfg: &InteractiveConfig,
    history_path: &Path,
) -> std::result::Result<DefaultEditor, Box<dyn std::error::Error>> {
    let rl_cfg = rustyline::Config::builder()
        .max_history_size(cfg.history_size.max(1))?
        .history_ignore_dups(true)?
        .auto_add_history(false)
        .build();
    let mut editor = DefaultEditor::with_config(rl_cfg)?;

    // Enter always submits the whole (possibly multi-line) buffer.
    editor.bind_sequence(
        KeyEvent(KeyCode::Enter, Modifiers::NONE),
        EventHandler::Simple(Cmd::AcceptLine),
    );

    if cfg.multiline {
        match cfg.newline_key.as_str() {
            // Goose-style: Ctrl+J inserts '\n' (LF arrives as Ctrl+J in raw mode).
            "alt+enter" => {
                editor.bind_sequence(
                    KeyEvent(KeyCode::Enter, Modifiers::ALT),
                    EventHandler::Simple(Cmd::Newline),
                );
            }
            // "backslash-enter" is handled in `read_tty_line`; keep default Enter.
            "backslash-enter" => {}
            _ => {
                editor.bind_sequence(KeyEvent::ctrl('j'), EventHandler::Simple(Cmd::Newline));
            }
        }
    }

    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = editor.load_history(history_path);
    Ok(editor)
}

fn save_history(editor: &mut DefaultEditor, history_path: &Path) {
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = editor.save_history(history_path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(history_path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Read one prompt from the TTY editor. With `backslash-enter`, a trailing
/// backslash continues on the next line; Ctrl+J multi-line is handled inside
/// rustyline itself.
fn read_tty_line(
    editor: &mut DefaultEditor,
    cfg: &InteractiveConfig,
    redactor: &SecretRedactor,
) -> InputResult {
    let mut buf = String::new();
    loop {
        let prompt = if buf.is_empty() { "❯ " } else { "  │ " };
        match editor.readline(prompt) {
            Ok(line) => {
                if cfg.multiline && cfg.newline_key == "backslash-enter" && line.ends_with('\\') {
                    buf.push_str(&line[..line.len() - 1]);
                    buf.push('\n');
                    continue;
                }
                if buf.is_empty() {
                    buf = line;
                } else {
                    buf.push_str(&line);
                }
                if !buf.trim().is_empty() {
                    let redacted = redactor.redact(&buf);
                    let _ = editor.add_history_entry(redacted);
                }
                return InputResult::Line(buf);
            }
            Err(ReadlineError::Interrupted) => return InputResult::Interrupted,
            Err(ReadlineError::Eof) => return InputResult::Eof,
            Err(e) => {
                eprintln!("input error: {}", e);
                return InputResult::Eof;
            }
        }
    }
}

async fn read_pipe_line() -> InputResult {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) => InputResult::Eof,
            Ok(_) => InputResult::Line(line.trim_end_matches(['\n', '\r']).to_string()),
            Err(_) => InputResult::Eof,
        }
    })
    .await
    .unwrap_or(InputResult::Eof)
}

// ---------------------------------------------------------------------------
// Signals
// ---------------------------------------------------------------------------

/// Chat-aware signal handling:
/// * SIGINT while an episode is active → cancel that episode only; REPL lives.
/// * second SIGINT (or SIGINT while idle) → exit 130.
/// * SIGTERM → cancel active episode and exit 143 after the grace period.
fn spawn_chat_signal_handler(cancel: CancelHandle, active: Arc<AtomicBool>, grace_ms: u64) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigint = match signal(SignalKind::interrupt()) {
                Ok(s) => s,
                Err(_) => return,
            };
            let mut sigterm = match signal(SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => return,
            };
            loop {
                tokio::select! {
                    _ = sigint.recv() => {
                        if active.load(Ordering::SeqCst) {
                            if cancel.is_cancelled() {
                                eprintln!("\n^C again — exiting");
                                std::process::exit(130);
                            }
                            eprintln!("\n^C received — cancelling current turn (press Ctrl+C again to exit)");
                            cancel.cancel();
                        } else {
                            eprintln!("\n^C received — exiting");
                            std::process::exit(130);
                        }
                    }
                    _ = sigterm.recv() => {
                        eprintln!("\nSIGTERM received — shutting down");
                        cancel.cancel();
                        tokio::time::sleep(std::time::Duration::from_millis(grace_ms)).await;
                        std::process::exit(143);
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (&cancel, &active, grace_ms);
            loop {
                if tokio::signal::ctrl_c().await.is_err() {
                    return;
                }
                if active.load(Ordering::SeqCst) {
                    if cancel.is_cancelled() {
                        std::process::exit(130);
                    }
                    cancel.cancel();
                } else {
                    std::process::exit(130);
                }
            }
        }
    });
}

pub(crate) fn init_observability(root: &Path, cfg: &Config) {
    let redactor = Arc::new(SecretRedactor::new());
    let dir = match &cfg.observability.log_dir {
        Some(d) if Path::new(d).is_absolute() => PathBuf::from(d),
        Some(d) => root.join(d),
        None => root.join(".agent").join("logs"),
    };
    let _ = std::fs::create_dir_all(&dir);
    let _ = observe::enforce_log_retention(&dir, cfg.observability.log_retention_days);
    observe::init_tracing(&cfg.observability.log_level, Some(&dir), false, redactor);
}

// ---------------------------------------------------------------------------
// Episode execution
// ---------------------------------------------------------------------------

async fn run_episode(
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
// Entry point
// ---------------------------------------------------------------------------

/// Printed when the chat ends (/exit, Ctrl+D, end of piped input): which
/// session was used, a short usage summary, and how to come back to it.
fn print_exit_summary(agent: &Agent, session_id: &str) {
    let ui = &agent.ui;
    println!();
    println!("{}", ui.paint("1;36", "━━ Session closed ━━"));
    println!(
        "  {}  {}",
        ui.paint("2", "Session "),
        ui.paint("1", session_id)
    );
    if let Ok(Some(s)) = agent.store.get_session(session_id) {
        println!(
            "  {}  {} turn(s) · {} in / {} out tokens · ${:.4}",
            ui.paint("2", "Usage   "),
            s.turn,
            s.input_tokens,
            s.output_tokens,
            s.cost_usd
        );
        println!("  {}  {}", ui.paint("2", "Repo    "), s.repo_root);
        if !s.prompt.trim().is_empty() {
            println!(
                "  {}  {}",
                ui.paint("2", "Prompt  "),
                truncate_str(&s.prompt.replace('\n', " "), 80)
            );
        }
    }
    println!(
        "  {}  {}",
        ui.paint("2", "Resume  "),
        ui.paint("32", &format!("cavesson chat --session {}", session_id))
    );
}

pub async fn run(root: PathBuf, opts: ChatOptions) -> Result<i32> {
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let overrides = CliOverrides {
        mode: opts.mode.clone(),
        provider: opts.provider.clone(),
        model: opts.model.clone(),
        base_url: opts.base_url.clone(),
        timeout_ms: opts.timeout,
        max_turns: opts.max_turns,
    };
    let loaded = config::load(&root, &overrides)?;
    let cfg = loaded.config;
    init_observability(&root, &cfg);

    let interactive =
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && !opts.json;
    let interactive_cfg = cfg.interactive.clone();
    let session_max_turns = opts.max_turns.unwrap_or(cfg.max_turns);
    let approver = pick_chat_approver(cfg.mode, opts.approve_pending, interactive, opts.json);

    let mut agent = Agent::build(
        &root,
        cfg,
        approver,
        CancellationToken::new(),
        Ui::terminal(opts.json),
    )
    .await?;

    let mut session_id = agent.open_chat_session(
        opts.session.as_deref(),
        opts.continue_last,
        session_max_turns,
    )?;

    let active = Arc::new(AtomicBool::new(false));
    spawn_chat_signal_handler(
        agent.cancel.clone(),
        active.clone(),
        agent.config.timeouts.cancel_grace_ms,
    );

    if agent.ui.json {
        println!(
            "{}",
            json!({
                "event": "chat.started",
                "session_id": session_id,
                "mode": agent.config.mode.to_string(),
                "provider": agent.router.primary().kind(),
                "model": agent.router.primary().model(),
                "interactive": interactive,
            })
        );
    } else if interactive {
        println!(
            "cavesson chat · session {} · mode {} · {}:{} · {}",
            session_id,
            agent.config.mode,
            agent.router.primary().kind(),
            agent.router.primary().model(),
            root.display()
        );
        println!("Enter sends · Ctrl+J inserts a newline · /help for commands · Ctrl+C cancels the current turn · Ctrl+D exits");
    }

    let history_file = history_path(&interactive_cfg, &root);
    let mut editor: Option<DefaultEditor> = if interactive {
        match build_editor(&interactive_cfg, &history_file) {
            Ok(e) => Some(e),
            Err(e) => {
                eprintln!(
                    "warning: line editor unavailable ({}); falling back to plain stdin",
                    e
                );
                None
            }
        }
    } else {
        None
    };

    loop {
        let input = if let Some(ed) = editor.as_mut() {
            read_tty_line(ed, &interactive_cfg, &agent.redactor)
        } else {
            read_pipe_line().await
        };
        let text = match input {
            InputResult::Eof => break,
            InputResult::Interrupted => {
                if interactive {
                    println!();
                }
                continue;
            }
            InputResult::Line(t) => t,
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }

        if !trimmed.contains('\n') {
            if let Some(cmd) = parse_slash(trimmed) {
                match handle_slash(
                    cmd,
                    &mut agent,
                    &mut session_id,
                    &opts,
                    interactive,
                    &root,
                    session_max_turns,
                ) {
                    Ok(SlashAction::Continue) => continue,
                    Ok(SlashAction::Exit) => break,
                    Err(e) => {
                        // A failing slash command must never kill the REPL.
                        eprintln!("error: {}", e);
                        if agent.ui.json {
                            println!(
                                "{}",
                                json!({"event": "chat.command_failed", "error": e.to_string()})
                            );
                        }
                        continue;
                    }
                }
            }
        }

        run_episode(
            &agent,
            &session_id,
            &text,
            &opts,
            &active,
            agent.config.interactive.show_usage_footer,
        )
        .await;
    }

    if let Some(ed) = editor.as_mut() {
        save_history(ed, &history_file);
    }
    agent.close_chat_session(&session_id)?;
    if agent.ui.json {
        println!(
            "{}",
            json!({"event": "chat.finished", "session_id": session_id, "exit_code": EXIT_OK})
        );
    } else {
        print_exit_summary(&agent, &session_id);
    }
    Ok(EXIT_OK)
}

#[cfg(test)]
mod tests {
    use super::*;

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
