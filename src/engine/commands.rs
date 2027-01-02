//! Everything the chat layer shares *around* an episode: the launch options
//! ([`ChatOptions`] and the REPL approver picker), the two approval channels
//! (`ChannelApprover` for TUI/GUI, [`SessionApprover`] for the line REPL),
//! slash-command parsing and execution ([`parse_slash`] / [`handle_slash`]),
//! the completion-menu list ([`SLASH_COMMANDS`]) and the GUI launch parser
//! ([`parse_launch_args`]). Behaviour here must not differ between front-ends —
//! the line REPL (the `interactive`-feature `crate::chat`) and [`super::Engine`] both run through it.

use crate::agent::{
    Agent, ApprovalDecision, ApprovalRequest, Approver, AutoApprover, DenyApprover, EventSink,
};
use crate::error::{HarnessError, Result};
use crate::llm::{ChatMessage, Role};
use crate::memory::WorkingContext;
use crate::replay;
use crate::security::{ApprovalMode, SecretRedactor};
use crate::tools::BoxFuture;
use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

use super::events::UiEvent;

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
/// for `Engine::resolve_approval`. Crate-visible: only the engine driver uses it.
pub(crate) struct ChannelApprover {
    sink: EventSink,
    pending: Mutex<HashMap<u64, oneshot::Sender<ApprovalChoice>>>,
    always: Mutex<HashSet<String>>,
    next_id: AtomicU64,
}

impl ChannelApprover {
    pub(crate) fn new(sink: EventSink) -> Self {
        Self {
            sink,
            pending: Mutex::new(HashMap::new()),
            always: Mutex::new(HashSet::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub(crate) fn resolve(&self, id: u64, choice: ApprovalChoice) -> bool {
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
    pub(crate) fn deny_all(&self) {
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
// Chat options shared by every front-end.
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
