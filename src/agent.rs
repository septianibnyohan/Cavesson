//! Agent loop driven by the formal state machine (PRD §7):
//! Idle → Planning → LlmStreaming → ToolValidating → ToolRunning →
//! Checkpointing → (Planning | Completed), with Cancelled / Failed sinks.

use crate::config::{repo_hash as compute_repo_hash, Config};
use crate::engine::UiEvent;
use crate::error::{HarnessError, Result, EXIT_BUDGET, EXIT_CANCELLED, EXIT_OK, EXIT_SECURITY};
use crate::llm::{
    build_provider, to_tool_defs, ChatMessage, LlmRequest, ModelRouter, Role, ToolCall,
};
use crate::mcp::McpHub;
use crate::memory::{MemoryManager, WorkingContext};
use crate::observe::OtlpExporter;
use crate::security::{permission_for, ApprovalMode, Permission, SecretRedactor, WorkspaceJail};
use crate::store::*;
use crate::tools::{
    describe_patch_targets, run_command_sandboxed, BoxFuture, ToolContext, ToolRegistry,
};
use crate::util::{now_millis, random_id, sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Formal state machine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum State {
    Idle,
    Planning,
    LlmStreaming,
    ToolValidating,
    ToolRunning,
    Checkpointing,
    Completed,
    Cancelled,
    Failed,
}

impl State {
    pub fn as_str(&self) -> &'static str {
        match self {
            State::Idle => "Idle",
            State::Planning => "Planning",
            State::LlmStreaming => "LlmStreaming",
            State::ToolValidating => "ToolValidating",
            State::ToolRunning => "ToolRunning",
            State::Checkpointing => "Checkpointing",
            State::Completed => "Completed",
            State::Cancelled => "Cancelled",
            State::Failed => "Failed",
        }
    }

    /// Legal transitions per PRD §7.1.
    #[allow(clippy::match_like_matches_macro)]
    pub fn can_transition_to(&self, next: State) -> bool {
        use State::*;
        match (self, next) {
            (Idle, Planning) => true,
            (Planning, LlmStreaming) | (Planning, Failed) => true,
            (LlmStreaming, ToolValidating)
            | (LlmStreaming, Checkpointing)
            | (LlmStreaming, Cancelled)
            | (LlmStreaming, Failed) => true,
            (ToolValidating, LlmStreaming)
            | (ToolValidating, ToolRunning)
            | (ToolValidating, Failed) => true,
            (ToolRunning, Checkpointing) | (ToolRunning, Cancelled) | (ToolRunning, Failed) => true,
            (ToolValidating, Cancelled) => true,
            (Checkpointing, Planning) | (Checkpointing, Completed) => true,
            (Checkpointing, Cancelled) | (Checkpointing, Failed) => true,
            _ => false,
        }
    }
}

/// Tracks the current state and enforces legal transitions.
#[derive(Debug, Clone)]
pub struct StateMachine {
    state: State,
}

impl StateMachine {
    pub fn new() -> Self {
        Self { state: State::Idle }
    }
    pub fn from_state(s: State) -> Self {
        Self { state: s }
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn transition(&mut self, next: State) -> Result<()> {
        if self.state == next {
            return Ok(());
        }
        if !self.state.can_transition_to(next) {
            return Err(HarnessError::Fatal(format!(
                "illegal state transition {} -> {}",
                self.state.as_str(),
                next.as_str()
            )));
        }
        self.state = next;
        Ok(())
    }

    /// Move to `target` by walking the shortest path of legal transitions.
    /// Fails if no legal path exists (e.g. leaving a terminal state).
    pub fn transition_via(&mut self, target: State) -> Result<()> {
        if self.state == target {
            return Ok(());
        }
        let path = self.path_to(target).ok_or_else(|| {
            HarnessError::Fatal(format!(
                "illegal state transition {} -> {}",
                self.state.as_str(),
                target.as_str()
            ))
        })?;
        for s in path {
            self.state = s;
        }
        Ok(())
    }

    fn path_to(&self, target: State) -> Option<Vec<State>> {
        use std::collections::{HashMap, VecDeque};
        const ALL: [State; 9] = [
            State::Idle,
            State::Planning,
            State::LlmStreaming,
            State::ToolValidating,
            State::ToolRunning,
            State::Checkpointing,
            State::Completed,
            State::Cancelled,
            State::Failed,
        ];
        let mut queue = VecDeque::new();
        let mut prev: HashMap<State, State> = HashMap::new();
        queue.push_back(self.state);
        while let Some(cur) = queue.pop_front() {
            if cur == target {
                // reconstruct path excluding the start state
                let mut path = vec![cur];
                let mut node = cur;
                while let Some(&p) = prev.get(&node) {
                    if p == self.state {
                        break;
                    }
                    path.push(p);
                    node = p;
                }
                path.reverse();
                return Some(path);
            }
            for &next in ALL.iter() {
                if next == self.state || prev.contains_key(&next) {
                    continue;
                }
                if cur.can_transition_to(next) {
                    prev.insert(next, cur);
                    queue.push_back(next);
                }
            }
        }
        None
    }
}

impl Default for StateMachine {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Approvals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub tool: String,
    pub tool_call_id: String,
    pub mode: String,
    pub summary: String,
    pub ambiguous_after_crash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecision {
    Approved,
    Denied,
}

pub trait Approver: Send + Sync {
    fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision>;
}

/// Approves everything (yolo mode, `--approve-pending`, tests).
pub struct AutoApprover;
impl Approver for AutoApprover {
    fn approve<'a>(&'a self, _req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async { ApprovalDecision::Approved })
    }
}

/// Denies everything (non-interactive runs without `--approve-pending`).
pub struct DenyApprover {
    pub reason: String,
}
impl Approver for DenyApprover {
    fn approve<'a>(&'a self, _req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async { ApprovalDecision::Denied })
    }
}

/// Interactive y/N prompt on stdin.
pub struct InteractiveApprover;
impl Approver for InteractiveApprover {
    fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            let prompt = format!(
                "[?] Approve {}? (mode: {})\n    {}\n    type y to approve, anything else to deny: ",
                req.tool, req.mode, req.summary
            );
            tokio::task::spawn_blocking(move || {
                use std::io::{IsTerminal, Write};
                print!("{}", prompt);
                let _ = std::io::stdout().flush();
                if !std::io::stdin().is_terminal() {
                    return ApprovalDecision::Denied;
                }
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_err() {
                    return ApprovalDecision::Denied;
                }
                let ans = line.trim().to_ascii_lowercase();
                if ans == "y" || ans == "yes" {
                    ApprovalDecision::Approved
                } else {
                    ApprovalDecision::Denied
                }
            })
            .await
            .unwrap_or(ApprovalDecision::Denied)
        })
    }
}

// ---------------------------------------------------------------------------
// UI sink
// ---------------------------------------------------------------------------

/// Receiver of structured UI events (used by the TUI and the desktop GUI).
pub type EventSink = Arc<dyn Fn(UiEvent) + Send + Sync>;

#[derive(Clone)]
pub struct Ui {
    pub json: bool,
    pub silent: bool,
    /// Use ANSI colors (stdout is a terminal and `NO_COLOR` is not set).
    pub color: bool,
    /// When set, nothing is printed: every message becomes a [`UiEvent`].
    pub sink: Option<EventSink>,
    /// Line-buffered markdown renderer for streamed assistant text.
    md: Arc<std::sync::Mutex<crate::md::MdStream>>,
}

impl Ui {
    pub fn terminal(json: bool) -> Self {
        use std::io::IsTerminal;
        let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Self {
            json,
            silent: false,
            color,
            sink: None,
            md: Arc::new(std::sync::Mutex::new(crate::md::MdStream::new(color))),
        }
    }
    pub fn silent() -> Self {
        Self {
            json: false,
            silent: true,
            color: false,
            sink: None,
            md: Arc::new(std::sync::Mutex::new(crate::md::MdStream::new(false))),
        }
    }
    /// A UI that forwards structured events instead of printing (TUI / GUI).
    pub fn with_sink(sink: EventSink) -> Self {
        Self {
            json: false,
            silent: false,
            color: false,
            sink: Some(sink),
            md: Arc::new(std::sync::Mutex::new(crate::md::MdStream::new(false))),
        }
    }

    /// Wrap `text` in an ANSI style (e.g. "32" green, "2" dim) when colors are on.
    pub fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{}m{}\x1b[0m", code, text)
        } else {
            text.to_string()
        }
    }

    /// Send a structured event to the sink (no-op for plain terminal / JSON).
    pub fn emit(&self, ev: UiEvent) {
        if self.silent {
            return;
        }
        if let Some(sink) = &self.sink {
            sink(ev);
        }
    }

    /// Print a progress message. JSON mode receives `plain` (stable, machine
    /// readable); a terminal receives the friendlier `pretty` text. An empty
    /// `pretty` hides the message from humans (terminal and sink alike).
    pub fn pretty(&self, plain: &str, pretty: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            if !pretty.is_empty() {
                self.emit(UiEvent::Log {
                    message: plain.to_string(),
                });
            }
        } else if self.json {
            println!("{}", json!({"event": "log", "message": plain}));
        } else if !pretty.is_empty() {
            println!("{}", pretty);
        }
    }

    /// Like [`Ui::pretty`], but front-ends with a sink get the structured `ev`.
    pub fn step(&self, ev: UiEvent, plain: &str, pretty: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(ev);
        } else {
            self.pretty(plain, pretty);
        }
    }

    pub fn text_delta(&self, s: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::Delta {
                text: s.to_string(),
            });
        } else if self.json {
            println!("{}", json!({"event": "assistant.delta", "text": s}));
        } else {
            use std::io::Write;
            let out = if self.color {
                let mut md = self.md.lock().unwrap_or_else(|e| e.into_inner());
                md.push(s)
            } else {
                s.to_string()
            };
            if !out.is_empty() {
                print!("{}", out);
                let _ = std::io::stdout().flush();
            }
        }
    }
    pub fn end_text(&self) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::EndText);
        } else if !self.json {
            use std::io::Write;
            let out = if self.color {
                let mut md = self.md.lock().unwrap_or_else(|e| e.into_inner());
                md.finish()
            } else {
                String::new()
            };
            if out.is_empty() {
                println!();
            } else {
                print!("{}", out);
                if !out.ends_with('\n') {
                    println!();
                }
            }
            let _ = std::io::stdout().flush();
        }
    }
    pub fn line(&self, msg: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::Log {
                message: msg.to_string(),
            });
        } else if self.json {
            println!("{}", json!({"event": "log", "message": msg}));
        } else {
            println!("{}", msg);
        }
    }
    pub fn event(&self, kind: &str, data: Value) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::Metrics {
                kind: kind.to_string(),
                data,
            });
        } else if self.json {
            println!("{}", json!({"event": kind, "data": data}));
        }
    }
}

// ---------------------------------------------------------------------------
// Cancellation handle
// ---------------------------------------------------------------------------

/// Shareable handle to the cancellation token of the *current* run/episode.
///
/// One-shot runs use a single token for the whole process. Interactive chat
/// swaps in a fresh token per episode while signal handlers keep a clone of
/// this handle, so Ctrl+C only cancels the active episode instead of killing
/// the REPL.
#[derive(Clone, Debug)]
pub struct CancelHandle {
    inner: Arc<std::sync::Mutex<CancellationToken>>,
}

impl CancelHandle {
    pub fn new(token: CancellationToken) -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(token)),
        }
    }

    /// Current token (cloned; cancelling the clone cancels the active episode).
    pub fn current(&self) -> CancellationToken {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Install a fresh token for the next episode. Returns it for convenience.
    pub fn reset(&self) -> CancellationToken {
        let token = CancellationToken::new();
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = token.clone();
        token
    }

    /// Cancel whatever is currently running.
    pub fn cancel(&self) {
        self.current().cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.current().is_cancelled()
    }
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

pub struct Agent {
    pub config: Config,
    pub repo_root: PathBuf,
    pub repo_hash: String,
    pub store: Arc<Store>,
    pub redactor: Arc<SecretRedactor>,
    pub jail: WorkspaceJail,
    pub registry: ToolRegistry,
    pub router: Arc<ModelRouter>,
    pub mcp: McpHub,
    pub approver: Arc<dyn Approver>,
    pub cancel: CancelHandle,
    pub ui: Ui,
    pub otlp: OtlpExporter,
}

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub session_id: Option<String>,
    pub prompt: String,
    pub resume: bool,
    pub approve_pending: bool,
    pub max_turns: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOutcome {
    pub session_id: String,
    pub status: String,
    pub exit_code: i32,
    pub turn: u32,
    pub final_answer: Option<String>,
    pub error: Option<String>,
}

impl RunOutcome {
    fn new(
        session_id: &str,
        status: &str,
        exit_code: i32,
        turn: u32,
        answer: Option<String>,
        error: Option<String>,
    ) -> Self {
        Self {
            session_id: session_id.to_string(),
            status: status.to_string(),
            exit_code,
            turn,
            final_answer: answer,
            error,
        }
    }
}

struct SessionCtx {
    session_id: String,
    /// Turns used inside the current episode (budget counter, resets per prompt).
    turn: u32,
    /// Monotonic turn sequence across the whole session (used as DB `turn_id`).
    turn_seq: u32,
    /// Episode (user prompt) index within a chat session (1-based).
    episode: u32,
    /// True for chat sessions: an episode finishing returns to `awaiting_input`
    /// instead of finalizing the session.
    chat: bool,
    /// Prompt of the active episode (used for memory retrieval).
    current_prompt: String,
    messages: Vec<ChatMessage>,
    completed_calls: HashSet<String>,
    validation_retries: u32,
    final_answer: Option<String>,
}

impl Agent {
    /// Build a runner from configuration: providers, router, MCP hub, store, jail.
    pub async fn build(
        repo_root: &Path,
        config: Config,
        approver: Arc<dyn Approver>,
        cancel: CancellationToken,
        ui: Ui,
    ) -> Result<Self> {
        let root = std::fs::canonicalize(repo_root).map_err(|e| {
            HarnessError::Config(format!(
                "cannot resolve repo root {}: {}",
                repo_root.display(),
                e
            ))
        })?;
        let jail = WorkspaceJail::new(&root)?;
        let repo_hash = compute_repo_hash(&root);

        let db_path = if Path::new(&config.storage.db_path).is_absolute() {
            PathBuf::from(&config.storage.db_path)
        } else {
            root.join(&config.storage.db_path)
        };
        let store = Arc::new(Store::open(&db_path)?);

        let redactor = Arc::new(SecretRedactor::new());

        let req_timeout = Duration::from_millis(config.timeouts.request_timeout_ms);
        let idle_timeout = Duration::from_millis(config.timeouts.stream_idle_timeout_ms);
        let primary = build_provider(&config.provider, req_timeout, idle_timeout);
        let fallback =
            usable_fallback(&config).map(|f| build_provider(f, req_timeout, idle_timeout));
        let router = Arc::new(ModelRouter::new(
            primary,
            fallback,
            config.retry.clone(),
            config.budget.clone(),
        ));

        let mut registry = ToolRegistry::builtin();
        let mut mcp = McpHub::empty().await;
        if !config.mcp.servers.is_empty() {
            mcp = McpHub::connect_all(&config.mcp.servers, redactor.clone()).await;
            for spec in mcp.tool_specs() {
                registry.register_mcp_tool(spec.name, spec.parameters);
            }
        }

        let otlp = OtlpExporter::new(
            config.observability.otlp_endpoint.clone(),
            config.observability.sampling_rate,
        );

        Ok(Self {
            config,
            repo_root: root,
            repo_hash,
            store,
            redactor,
            jail,
            registry,
            router,
            mcp,
            approver,
            cancel: CancelHandle::new(cancel),
            ui,
            otlp,
        })
    }

    fn tool_ctx(&self) -> ToolContext {
        ToolContext {
            jail: self.jail.clone(),
            repo_root: self.repo_root.clone(),
            config: Arc::new(self.config.clone()),
            redactor: self.redactor.clone(),
            cancel: self.cancel.current(),
        }
    }

    fn memory(&self) -> MemoryManager {
        MemoryManager::new(
            self.store.clone(),
            self.repo_hash.clone(),
            self.config.memory.episodic_ttl_days,
            self.config.memory.max_episodic_entries,
        )
    }

    fn system_prompt(&self, prompt: &str) -> String {
        let memory = self.memory().render_for_prompt(prompt, 5);
        format!(
            "You are cavesson, a precise and careful coding agent working inside a local repository.\n\
             Repository root: {root}\n\
             Approval mode: {mode}\n\
             Rules:\n\
             - Inspect files before editing (read_file, search_code, list_dir).\n\
             - Only change files with apply_patch using unified diffs with repo-relative paths and `--- a/`/`+++ b/` headers.\n\
             - Every path must stay inside the repository root.\n\
             - Verify your work with run_command (build/tests) before claiming success.\n\
             - Keep answers concise; explain what you changed and what you verified.\n\
             {memory}",
            root = self.repo_root.display(),
            mode = self.config.mode,
            memory = if memory.is_empty() { String::new() } else { format!("Relevant memory:\n{}", memory) },
        )
    }

    fn append_event(
        &self,
        session_id: &str,
        turn: Option<u32>,
        event_type: &str,
        tool_call_id: Option<&str>,
        status: Option<&str>,
        payload: Value,
    ) -> Result<i64> {
        let safe = self.redactor.redact_json(&payload);
        self.store
            .append_event(session_id, turn, event_type, tool_call_id, status, &safe)
    }

    // ------------------------------------------------------------------ run entry

    pub async fn run(&self, opts: RunOptions) -> Result<RunOutcome> {
        if opts.resume {
            self.resume(opts).await
        } else {
            self.fresh(opts).await
        }
    }

    async fn fresh(&self, opts: RunOptions) -> Result<RunOutcome> {
        // Startup housekeeping: expire memory entries.
        let _ = self.store.prune_expired_memory();

        let session_id = opts.session_id.clone().unwrap_or_else(|| random_id("ses"));
        let max_turns = opts.max_turns.unwrap_or(self.config.max_turns);
        self.store.create_session(
            &session_id,
            &self.repo_hash,
            &self.repo_root.to_string_lossy(),
            &self.config.mode.to_string(),
            &opts.prompt,
            Some(self.router.primary().kind()),
            Some(self.router.primary().model()),
            max_turns,
        )?;
        self.append_event(
            &session_id,
            Some(0),
            EV_SESSION_STARTED,
            None,
            Some("running"),
            json!({
                "prompt": opts.prompt,
                "mode": self.config.mode.to_string(),
                "provider": self.router.primary().kind(),
                "model": self.router.primary().model(),
                "max_turns": max_turns,
                "repo_hash": self.repo_hash,
            }),
        )?;

        self.ui.line(&format!(
            "❯ cavesson run --session {} --mode {} (provider: {}:{})",
            session_id,
            self.config.mode,
            self.router.primary().kind(),
            self.router.primary().model()
        ));

        let system = self.system_prompt(&opts.prompt);
        let mut sctx = SessionCtx {
            session_id: session_id.clone(),
            turn: 0,
            turn_seq: 0,
            episode: 1,
            chat: false,
            current_prompt: opts.prompt.clone(),
            messages: vec![
                ChatMessage::system(system),
                ChatMessage::user(opts.prompt.clone()),
            ],
            completed_calls: HashSet::new(),
            validation_retries: 0,
            final_answer: None,
        };
        let mut sm = StateMachine::new();
        // Initial checkpoint so the session is always resumable.
        self.checkpoint(&mut sm, &sctx, State::Idle)?;

        self.drive(&mut sm, &mut sctx, max_turns).await
    }

    async fn resume(&self, opts: RunOptions) -> Result<RunOutcome> {
        let session_id = opts
            .session_id
            .clone()
            .ok_or_else(|| HarnessError::Usage("resume requires a session_id".into()))?;
        let session = self
            .store
            .get_session(&session_id)?
            .ok_or_else(|| HarnessError::Usage(format!("session '{}' not found", session_id)))?;
        if session.status == "completed" {
            return Err(HarnessError::Usage(format!(
                "session '{}' is already completed; use `cavesson replay {}` to inspect it",
                session_id, session_id
            )));
        }
        if session.kind == "chat" && session.status == "awaiting_input" {
            return Err(HarnessError::Usage(format!(
                "session '{}' is a chat session waiting for input; continue it with `cavesson chat --session {}`",
                session_id, session_id
            )));
        }
        // A session belongs to one repository.
        if session.repo_hash != self.repo_hash {
            return Err(HarnessError::security(
                "REPO_MISMATCH",
                format!(
                    "session '{}' belongs to a different repository (repo_hash mismatch)",
                    session_id
                ),
            ));
        }

        let cp = self.store.latest_checkpoint(&session_id)?.ok_or_else(|| {
            HarnessError::Fatal(format!("session '{}' has no checkpoint", session_id))
        })?;

        let snapshot = &cp.snapshot;
        let mut messages: Vec<ChatMessage> = snapshot
            .get("history")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let turn = snapshot
            .get("turn")
            .and_then(|v| v.as_u64())
            .unwrap_or(session.turn as u64) as u32;
        let completed_calls: HashSet<String> = snapshot
            .get("completed_tool_calls")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let validation_retries = snapshot
            .get("validation_retries")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32;

        if messages.is_empty() {
            return Err(HarnessError::Fatal(format!(
                "checkpoint for session '{}' has no conversation history",
                session_id
            )));
        }
        // Older checkpoints (written before the compaction fix) may have lost the
        // system prompt: restore it so personas/rules survive resume.
        if messages
            .first()
            .map(|m| m.role != Role::System)
            .unwrap_or(true)
        {
            messages.insert(0, ChatMessage::system(self.system_prompt(&session.prompt)));
        }
        // NOTE: orphan/legacy tool messages are repaired later, right before each
        // provider request (drive()), because at this point the history may
        // legitimately contain in-flight tool calls without results yet.

        let max_turns = opts.max_turns.unwrap_or(session.max_turns);
        self.append_event(
            &session_id,
            Some(turn),
            EV_SESSION_RESUMED,
            None,
            Some("running"),
            json!({"from_checkpoint": cp.id, "last_event_seq": cp.last_event_seq, "turn": turn}),
        )?;
        self.store.update_session_status(&session_id, "running")?;
        self.ui.line(&format!(
            "[resume] session {} from checkpoint #{} (seq_id={}), turn {}/{}",
            session_id, cp.id, cp.last_event_seq, turn, max_turns
        ));

        // --- Crash recovery: reconcile tool calls that were in flight ---------
        self.reconcile_inflight_tools(&session_id, turn, &mut messages, opts.approve_pending)
            .await?;
        let episode = snapshot
            .get("episode")
            .and_then(|v| v.as_u64())
            .unwrap_or(1) as u32;
        let current_prompt = first_user_prompt(&messages);
        let mut sctx = SessionCtx {
            session_id: session_id.clone(),
            turn,
            turn_seq: turn,
            episode,
            chat: session.kind == "chat",
            current_prompt,
            messages,
            completed_calls,
            validation_retries,
            final_answer: None,
        };

        let state = match snapshot
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("Checkpointing")
        {
            "Idle" => State::Idle,
            "Planning" => State::Planning,
            "LlmStreaming" => State::LlmStreaming,
            "ToolValidating" => State::ToolValidating,
            "ToolRunning" => State::ToolRunning,
            _ => State::Checkpointing,
        };
        let mut sm = StateMachine::from_state(state);
        self.drive(&mut sm, &mut sctx, max_turns).await
    }

    // ------------------------------------------------------------------ chat / episodes

    /// Resolve the chat session to use: continue an explicit `--session`,
    /// continue the latest chat session for this repo (`--continue`), or
    /// create a fresh one.
    pub fn open_chat_session(
        &self,
        session_id: Option<&str>,
        continue_last: bool,
        max_turns: u32,
    ) -> Result<String> {
        if let Some(id) = session_id {
            let s = self
                .store
                .get_session(id)?
                .ok_or_else(|| HarnessError::Usage(format!("session '{}' not found", id)))?;
            if s.repo_hash != self.repo_hash {
                return Err(HarnessError::security(
                    "REPO_MISMATCH",
                    format!(
                        "session '{}' belongs to a different repository (repo_hash mismatch)",
                        id
                    ),
                ));
            }
            if s.kind != "chat" {
                return Err(HarnessError::Usage(format!(
                    "session '{}' is not a chat session (kind={})",
                    id, s.kind
                )));
            }
            return Ok(s.session_id);
        }
        if continue_last {
            let s = self
                .store
                .latest_chat_session(&self.repo_hash)?
                .ok_or_else(|| {
                    HarnessError::Usage(
                        "no chat session found for this repository; run `cavesson chat` to start one"
                            .into(),
                    )
                })?;
            return Ok(s.session_id);
        }
        let id = random_id("ses");
        self.store.create_chat_session(
            &id,
            &self.repo_hash,
            &self.repo_root.to_string_lossy(),
            &self.config.mode.to_string(),
            Some(self.router.primary().kind()),
            Some(self.router.primary().model()),
            max_turns,
        )?;
        self.append_event(
            &id,
            None,
            EV_SESSION_STARTED,
            None,
            Some("awaiting_input"),
            json!({
                "prompt": "",
                "mode": self.config.mode.to_string(),
                "provider": self.router.primary().kind(),
                "model": self.router.primary().model(),
                "max_turns": max_turns,
                "repo_hash": self.repo_hash,
                "kind": "chat",
            }),
        )?;
        Ok(id)
    }

    /// Run one episode (one user prompt → final answer/cancel/fail) inside a
    /// chat session, continuing from the latest checkpoint history. The session
    /// stays alive in `awaiting_input` afterwards.
    pub async fn continue_episode(
        &self,
        session_id: &str,
        prompt: &str,
        max_turns: Option<u32>,
        approve_pending: bool,
    ) -> Result<RunOutcome> {
        let _ = self.store.prune_expired_memory();
        let session = self
            .store
            .get_session(session_id)?
            .ok_or_else(|| HarnessError::Usage(format!("session '{}' not found", session_id)))?;
        if session.repo_hash != self.repo_hash {
            return Err(HarnessError::security(
                "REPO_MISMATCH",
                format!(
                    "session '{}' belongs to a different repository (repo_hash mismatch)",
                    session_id
                ),
            ));
        }
        if session.kind != "chat" {
            return Err(HarnessError::Usage(format!(
                "session '{}' is not a chat session; use `cavesson resume {}`",
                session_id, session_id
            )));
        }

        let cp = self.store.latest_checkpoint(session_id)?;
        let (mut messages, completed_calls, validation_retries, turn_seq, episode) = match &cp {
            Some(cp) => {
                let snapshot = &cp.snapshot;
                let messages: Vec<ChatMessage> = snapshot
                    .get("history")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let turn_seq = snapshot
                    .get("turn_seq")
                    .and_then(|v| v.as_u64())
                    .or_else(|| snapshot.get("turn").and_then(|v| v.as_u64()))
                    .unwrap_or(session.turn as u64) as u32;
                let completed_calls: HashSet<String> = snapshot
                    .get("completed_tool_calls")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                let validation_retries = snapshot
                    .get("validation_retries")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32;
                let prev_episode = snapshot
                    .get("episode")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32;
                (
                    messages,
                    completed_calls,
                    validation_retries,
                    turn_seq,
                    prev_episode + 1,
                )
            }
            None => (Vec::new(), HashSet::new(), 0, 0u32, 1u32),
        };

        // A previous process may have crashed mid-episode (`running`): reconcile
        // in-flight tool calls before continuing the conversation.
        if session.status == "running" && cp.is_some() {
            self.reconcile_inflight_tools(session_id, turn_seq, &mut messages, approve_pending)
                .await?;
        }

        // Drop dangling tool calls left behind by a previous failed/cancelled
        // episode (e.g. approval denied before the tool result was recorded),
        // otherwise the next episode would re-execute them as "pending".
        messages = crate::memory::fix_tool_pairing(messages);

        // Refresh the leading system prompt (memory retrieval uses this prompt).
        let system = self.system_prompt(prompt);
        match messages.first_mut() {
            Some(m) if m.role == Role::System => *m = ChatMessage::system(system),
            _ => messages.insert(0, ChatMessage::system(system)),
        }
        messages.push(ChatMessage::user(prompt.to_string()));

        if session.prompt.is_empty() {
            self.store.update_session_prompt(session_id, prompt)?;
        }
        self.store.update_session_status(session_id, "running")?;
        self.append_event(
            session_id,
            Some(turn_seq),
            EV_CHAT_PROMPT,
            None,
            Some("running"),
            json!({
                "episode": episode,
                "prompt": prompt,
                "mode": self.config.mode.to_string(),
                "provider": self.router.primary().kind(),
                "model": self.router.primary().model(),
            }),
        )?;

        let max_turns = max_turns.unwrap_or(session.max_turns);
        let mut sctx = SessionCtx {
            session_id: session_id.to_string(),
            turn: 0,
            turn_seq,
            episode,
            chat: true,
            current_prompt: prompt.to_string(),
            messages,
            completed_calls,
            validation_retries,
            final_answer: None,
        };
        let mut sm = StateMachine::new();
        self.checkpoint(&mut sm, &sctx, State::Idle)?;
        self.drive(&mut sm, &mut sctx, max_turns).await
    }

    /// Finalize a chat session (`/exit` or EOF).
    pub fn close_chat_session(&self, session_id: &str) -> Result<()> {
        let Some(session) = self.store.get_session(session_id)? else {
            return Ok(());
        };
        if session.status == "completed" {
            return Ok(());
        }
        let episodes = self
            .store
            .latest_checkpoint(session_id)?
            .and_then(|c| c.snapshot.get("episode").and_then(|v| v.as_u64()))
            .unwrap_or(0);
        self.store.finalize_session(session_id, "completed", None)?;
        self.append_event(
            session_id,
            Some(session.turn),
            EV_SESSION_COMPLETED,
            None,
            Some("completed"),
            json!({"exit_code": EXIT_OK, "episodes": episodes, "kind": "chat"}),
        )?;
        Ok(())
    }

    /// Force context compaction on the latest checkpoint (used by `/compact`).
    pub fn force_compact(&self, session_id: &str) -> Result<(usize, usize)> {
        let cp = self.store.latest_checkpoint(session_id)?.ok_or_else(|| {
            HarnessError::Usage(format!(
                "session '{}' has no conversation history yet",
                session_id
            ))
        })?;
        let snapshot = cp.snapshot.clone();
        let messages: Vec<ChatMessage> = snapshot
            .get("history")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let before = messages.len();
        let cur_prompt = snapshot
            .get("current_prompt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let mut ctx = WorkingContext::new(
            self.system_prompt(&cur_prompt),
            self.config.effective_context_tokens(),
            self.config.context.compaction_threshold,
        );
        ctx.messages = messages;
        if !ctx.compact() {
            return Ok((before, before));
        }
        let after = ctx.messages.len();
        let turn_seq = snapshot
            .get("turn_seq")
            .and_then(|v| v.as_u64())
            .or_else(|| snapshot.get("turn").and_then(|v| v.as_u64()))
            .unwrap_or(0) as u32;
        let mut new_snapshot = snapshot.clone();
        new_snapshot["history"] = serde_json::to_value(&ctx.messages)?;
        new_snapshot["state"] = json!("Checkpointing");
        let safe = self.redactor.redact_json(&new_snapshot);
        let hash_src = serde_json::to_string(&json!({
            "turn": turn_seq,
            "episode": snapshot.get("episode").cloned().unwrap_or(json!(1)),
            "completed": snapshot.get("completed_tool_calls").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0),
            "messages": after,
        }))
        .unwrap_or_default();
        let state_hash = sha256_hex(hash_src.as_bytes());
        self.store.save_checkpoint(
            session_id,
            Some(turn_seq),
            "Checkpointing",
            &safe,
            &state_hash,
        )?;
        self.append_event(
            session_id,
            Some(turn_seq),
            "context.compacted",
            None,
            Some("ok"),
            json!({"before": before, "after": after, "manual": true}),
        )?;
        Ok((before, after))
    }

    /// Runtime mode switch (`/mode`).
    pub fn set_mode(&mut self, mode: ApprovalMode) {
        self.config.mode = mode;
    }

    /// Runtime approver swap (used with `/mode` and the chat approver).
    pub fn set_approver(&mut self, approver: Arc<dyn Approver>) {
        self.approver = approver;
    }

    /// Runtime model switch (`/model`): rebuild the provider/router while
    /// preserving accumulated usage.
    pub fn set_model(&mut self, model: &str) {
        self.config.provider.model = model.to_string();
        let usage = self.router.usage();
        let req_timeout = Duration::from_millis(self.config.timeouts.request_timeout_ms);
        let idle = Duration::from_millis(self.config.timeouts.stream_idle_timeout_ms);
        let primary = build_provider(&self.config.provider, req_timeout, idle);
        let fallback = usable_fallback(&self.config).map(|f| build_provider(f, req_timeout, idle));
        self.router = Arc::new(ModelRouter::new(
            primary,
            fallback,
            self.config.retry.clone(),
            self.config.budget.clone(),
        ));
        self.router.set_usage(usage);
    }

    /// Look at tool_calls that were `started` but never completed and decide
    /// what to do (PRD §7.2): read-only tools may be re-run automatically,
    /// mutating tools are flagged `ambiguous_after_crash` and require explicit
    /// confirmation before being re-run. Tool calls that already have a
    /// `completed` record are never executed again — their stored result is
    /// replayed into the conversation history.
    async fn reconcile_inflight_tools(
        &self,
        session_id: &str,
        turn: u32,
        messages: &mut Vec<ChatMessage>,
        approve_pending: bool,
    ) -> Result<()> {
        // 1. Any tool call still `started` was interrupted mid-flight.
        for rec in self.store.list_tool_calls(session_id)? {
            if rec.status == "started" && rec.result.is_none() {
                self.store.tool_call_set_status(
                    session_id,
                    &rec.tool_call_id,
                    "ambiguous_after_crash",
                )?;
            }
        }

        // 2. Tool calls requested by the model that have no tool result yet.
        let have_result: HashSet<String> = messages
            .iter()
            .filter(|m| m.role == Role::Tool)
            .filter_map(|m| m.tool_call_id.clone())
            .collect();
        let mut missing: Vec<(String, String)> = Vec::new();
        for m in messages.iter() {
            if m.role == Role::Assistant {
                for tc in &m.tool_calls {
                    if !have_result.contains(&tc.id) {
                        missing.push((tc.id.clone(), tc.name.clone()));
                    }
                }
            }
        }

        for (id, name) in missing {
            match self.store.get_tool_call(session_id, &id)? {
                Some(r) if r.status == "completed" => {
                    // Completed before the crash: never execute again.
                    if let Some(result) = r.result {
                        let content = result
                            .get("content")
                            .and_then(|c| c.as_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| serde_json::to_string(&result).unwrap_or_default());
                        insert_tool_result(messages, &id, content);
                        self.append_event(
                            session_id,
                            Some(turn),
                            EV_TOOL_COMPLETED,
                            Some(&id),
                            Some("replayed_from_store"),
                            json!({"skipped": true, "reason": "already completed before crash"}),
                        )?;
                        self.ui.line(&format!(
                            "[resume] skipped completed tool call {} (idempotent)",
                            id
                        ));
                    }
                }
                Some(r) if r.status == "ambiguous_after_crash" => {
                    if self.registry.is_read_only(&name) {
                        // Safe to re-run automatically; drive() will pick it up.
                        self.append_event(
                            session_id,
                            Some(turn),
                            EV_TOOL_AMBIGUOUS,
                            Some(&id),
                            Some("rerun_read_only"),
                            json!({"tool": name}),
                        )?;
                        self.ui.line(&format!(
                            "[resume] read-only tool `{}` ({}) will be re-run",
                            name, id
                        ));
                    } else {
                        // Mutating tool interrupted mid-flight: ask the user.
                        let req = ApprovalRequest {
                            tool: name.clone(),
                            tool_call_id: id.clone(),
                            mode: self.config.mode.to_string(),
                            summary: format!(
                                "Mutating tool `{}` was interrupted by a crash (side effects unknown). Re-running may duplicate effects. Re-run?",
                                name
                            ),
                            ambiguous_after_crash: true,
                        };
                        self.append_event(
                            session_id,
                            Some(turn),
                            EV_APPROVAL_REQUESTED,
                            Some(&id),
                            Some("pending"),
                            json!({"tool": name, "ambiguous_after_crash": true}),
                        )?;
                        let decision = if approve_pending || self.config.mode == ApprovalMode::Yolo
                        {
                            ApprovalDecision::Approved
                        } else {
                            self.approver.approve(&req).await
                        };
                        if decision == ApprovalDecision::Approved {
                            self.append_event(
                                session_id,
                                Some(turn),
                                EV_APPROVAL_GRANTED,
                                Some(&id),
                                Some("ok"),
                                json!({"ambiguous_after_crash": true}),
                            )?;
                            // Left pending; drive() executes it again.
                        } else {
                            self.append_event(
                                session_id,
                                Some(turn),
                                EV_APPROVAL_DENIED,
                                Some(&id),
                                Some("denied"),
                                json!({"ambiguous_after_crash": true}),
                            )?;
                            self.store.tool_call_failed(
                                session_id,
                                &id,
                                &json!({"error": "ambiguous_after_crash: user declined re-execution"}),
                            )?;
                            insert_tool_result(
                                messages,
                                &id,
                                json!({
                                    "error": "ambiguous_after_crash",
                                    "detail": "The previous execution was interrupted by a crash and the user declined re-execution. Do not assume it ran; verify repository state first."
                                })
                                .to_string(),
                            );
                        }
                    }
                }
                Some(r) if r.status == "failed" => {
                    if let Some(result) = r.result {
                        insert_tool_result(
                            messages,
                            &id,
                            serde_json::to_string(&result).unwrap_or_default(),
                        );
                    }
                }
                _ => {
                    // No journal record (crash before the write): stays pending and is re-run.
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ main loop

    async fn drive(
        &self,
        sm: &mut StateMachine,
        sctx: &mut SessionCtx,
        max_turns: u32,
    ) -> Result<RunOutcome> {
        let ctx_tools = self.tool_ctx();
        let tool_defs = to_tool_defs(&self.registry.specs());

        loop {
            // ---- Cancellation gate -----------------------------------------
            if self.cancel.is_cancelled() {
                return self.finish_cancelled(sm, sctx).await;
            }
            // ---- Budget gate: cost / tokens ---------------------------------
            if let Some(reason) = self.router.budget_exceeded() {
                return self
                    .finish_failed(
                        sm,
                        sctx,
                        &format!("budget exceeded: {}", reason),
                        EXIT_BUDGET,
                    )
                    .await;
            }

            // ---- Pending tool calls from the last assistant message? --------
            let pending = self.pending_tool_calls(sctx);
            if !pending.is_empty() {
                match self.execute_pending(sm, sctx, &pending, &ctx_tools).await? {
                    ToolPhaseOutcome::Continue => continue,
                    ToolPhaseOutcome::Cancelled => return self.finish_cancelled(sm, sctx).await,
                    ToolPhaseOutcome::Failed { message, code } => {
                        return self.finish_failed(sm, sctx, &message, code).await
                    }
                }
            }

            // ---- Need another LLM turn --------------------------------------
            if sctx.turn >= max_turns {
                return self
                    .finish_failed(
                        sm,
                        sctx,
                        &format!("max_turns reached ({})", max_turns),
                        EXIT_BUDGET,
                    )
                    .await;
            }
            sctx.turn += 1;
            sctx.turn_seq += 1;
            let turn = sctx.turn;
            let seq = sctx.turn_seq;

            sm.transition_via(State::Planning)?;
            self.append_event(
                &sctx.session_id,
                Some(seq),
                EV_TURN_STARTED,
                None,
                Some("running"),
                json!({"turn": seq, "turn_in_episode": turn, "episode": sctx.episode}),
            )?;
            self.ui.step(
                UiEvent::Turn { turn, max_turns },
                &format!("[turn {}/{}] planning", turn, max_turns),
                &format!(
                    "\n{}",
                    self.ui.paint("1;36", &format!("━━ Turn {} ━━", turn))
                ),
            );

            // On the final allowed turn, disable tools and nudge the model to
            // answer, so the run ends with a final answer instead of being cut
            // off mid-tool-loop with exit 4.
            let final_turn = turn >= max_turns;
            if final_turn {
                const NUDGE_MARKER: &str = "[harness] Turn limit reached";
                let already_nudged = sctx
                    .messages
                    .last()
                    .and_then(|m| m.content.as_deref())
                    .map(|c| c.starts_with(NUDGE_MARKER))
                    .unwrap_or(false);
                if !already_nudged {
                    sctx.messages.push(ChatMessage::user(format!(
                        "{} (max_turns = {}). Tools are disabled for this turn: stop calling tools and provide your final answer now, summarizing what you found and what remains to be done.",
                        NUDGE_MARKER, max_turns
                    )));
                }
            }

            // Compaction when the working context exceeds the token budget.
            let prompt_for_memory = if sctx.current_prompt.is_empty() {
                self.session_prompt(sctx)
            } else {
                sctx.current_prompt.clone()
            };
            let mut ctx = WorkingContext::new(
                self.system_prompt(&prompt_for_memory),
                self.config.effective_context_tokens(),
                self.config.context.compaction_threshold,
            );
            ctx.messages = sctx.messages.clone();
            if ctx.should_compact() {
                let before = ctx.messages.len();
                if ctx.compact() {
                    sctx.messages = ctx.messages.clone();
                    self.ui.line(&format!(
                        "[context] compacted {} -> {} messages",
                        before,
                        sctx.messages.len()
                    ));
                    self.append_event(
                        &sctx.session_id,
                        Some(seq),
                        "context.compacted",
                        None,
                        Some("ok"),
                        json!({"before": before, "after": sctx.messages.len(), "estimated_tokens": ctx.estimate_tokens()}),
                    )?;
                }
            }

            // Defensive repair: never send orphan `tool` messages or unpaired
            // `tool_calls` to the provider (it would reject the request with 400).
            sctx.messages = crate::memory::fix_tool_pairing(std::mem::take(&mut sctx.messages));

            // Local TTFT overhead measurement: context assembly + request serialization.
            let local_start = std::time::Instant::now();
            let req = LlmRequest {
                model: String::new(), // provider default
                messages: sctx.messages.clone(),
                tools: if final_turn {
                    Vec::new()
                } else {
                    tool_defs.clone()
                },
                max_output_tokens: None,
                temperature: None,
            };
            let _serialized_len = serde_json::to_string(&req).map(|s| s.len()).unwrap_or(0);
            let ttft_local_ms = local_start.elapsed().as_millis() as u64;

            sm.transition_via(State::LlmStreaming)?;
            let trace_id = self.store.insert_llm_trace(
                &sctx.session_id,
                seq,
                Some(self.router.primary().kind()),
                Some(self.router.primary().model()),
                &crate::llm::redact_request(&req, &self.redactor),
            )?;
            self.append_event(
                &sctx.session_id,
                Some(seq),
                EV_LLM_REQUEST,
                None,
                Some("sent"),
                json!({"turn": seq, "model": self.router.primary().model(), "messages": req.messages.len(), "tools": req.tools.len()}),
            )?;

            let ui = self.ui.clone();
            let on_text = move |delta: &str| {
                ui.text_delta(delta);
            };
            let cancel_token = self.cancel.current();
            let resp = match self.router.complete(&req, &cancel_token, &on_text).await {
                Ok(r) => r,
                Err(e) => {
                    use crate::llm::LlmErrorKind::*;
                    match e.kind {
                        Cancelled => return self.finish_cancelled(sm, sctx).await,
                        Budget => {
                            let msg = format!("budget exceeded: {}", e.message);
                            return self.finish_failed(sm, sctx, &msg, EXIT_BUDGET).await;
                        }
                        _ => {
                            let msg = format!("LLM request failed: {}", e);
                            return self.finish_failed(sm, sctx, &msg, 1).await;
                        }
                    }
                }
            };
            self.ui.end_text();

            let provider_kind = self.router.primary().kind().to_string();
            self.store.complete_llm_trace(
                trace_id,
                &crate::llm::redact_response(&resp, &self.redactor),
                resp.ttft_provider_ms.map(|v| v as i64),
                Some(ttft_local_ms as i64),
                Some(resp.input_tokens as i64),
                Some(resp.output_tokens as i64),
            )?;
            let usage = self.router.usage();
            self.store.update_session_usage(
                &sctx.session_id,
                seq,
                usage.input_tokens,
                usage.output_tokens,
                usage.cost_usd,
                Some(&provider_kind),
                Some(&resp.model),
            )?;
            self.append_event(
                &sctx.session_id,
                Some(seq),
                EV_LLM_RESPONSE,
                None,
                Some("ok"),
                json!({
                    "provider": resp.provider,
                    "finish_reason": resp.finish_reason,
                    "input_tokens": resp.input_tokens,
                    "output_tokens": resp.output_tokens,
                    "ttft_provider_ms": resp.ttft_provider_ms,
                    "ttft_local_overhead_ms": ttft_local_ms,
                    "tool_calls": resp.tool_calls.iter().map(|t| json!({"id": t.id, "name": t.name})).collect::<Vec<_>>(),
                    "text": resp.text,
                }),
            )?;
            self.ui.event(
                "llm.response",
                json!({"turn": turn, "tokens_in": resp.input_tokens, "tokens_out": resp.output_tokens, "ttft_provider_ms": resp.ttft_provider_ms, "ttft_local_ms": ttft_local_ms}),
            );
            self.otlp.export_span(
                "llm.request",
                json!({"session_id": sctx.session_id, "turn": turn, "provider": resp.provider, "input_tokens": resp.input_tokens, "output_tokens": resp.output_tokens}),
                &self.redactor,
            );

            // ---- Final answer or tool calls ---------------------------------
            if resp.tool_calls.is_empty() {
                sctx.final_answer = Some(resp.text.clone());
                sctx.messages
                    .push(ChatMessage::assistant(Some(resp.text.clone()), vec![]));
                sm.transition_via(State::Checkpointing)?;
                self.append_event(
                    &sctx.session_id,
                    Some(seq),
                    EV_TURN_COMPLETED,
                    None,
                    Some("ok"),
                    json!({"turn": seq, "final": true, "episode": sctx.episode}),
                )?;
                self.checkpoint(sm, sctx, State::Checkpointing)?;

                sm.transition_via(State::Completed)?;
                if sctx.chat {
                    // Chat episode finished: keep the session alive and wait
                    // for the next prompt instead of finalizing it.
                    self.store.finalize_session(
                        &sctx.session_id,
                        "awaiting_input",
                        Some(&resp.text),
                    )?;
                    self.append_event(
                        &sctx.session_id,
                        Some(seq),
                        EV_EPISODE_COMPLETED,
                        None,
                        Some("ok"),
                        json!({
                            "episode": sctx.episode,
                            "turns": turn,
                            "exit_code": EXIT_OK,
                        }),
                    )?;
                } else {
                    self.store
                        .finalize_session(&sctx.session_id, "completed", Some(&resp.text))?;
                    self.append_event(
                        &sctx.session_id,
                        Some(seq),
                        EV_SESSION_COMPLETED,
                        None,
                        Some("completed"),
                        json!({"exit_code": EXIT_OK, "turns": turn}),
                    )?;
                }
                // Episodic memory: remember the outcome of this episode/session.
                let mem = self.memory();
                let summary = format!(
                    "Session on prompt '{}' completed in {} turns: {}",
                    truncate(
                        &if sctx.current_prompt.is_empty() {
                            self.session_prompt(sctx)
                        } else {
                            sctx.current_prompt.clone()
                        },
                        80
                    ),
                    turn,
                    truncate(&resp.text, 160)
                );
                let _ = mem.remember(
                    "session_outcome",
                    &summary,
                    &json!({"session_id": sctx.session_id, "turns": seq, "episode": sctx.episode}),
                );
                self.append_event(
                    &sctx.session_id,
                    Some(seq),
                    EV_MEMORY_WRITTEN,
                    None,
                    Some("ok"),
                    json!({"kind": "session_outcome"}),
                )?;

                if sctx.chat {
                    // The chat footer already summarises the episode for humans.
                    self.ui.pretty(
                        &format!(
                            "[done] episode {} finished in {} turns (session {})",
                            sctx.episode, turn, sctx.session_id
                        ),
                        "",
                    );
                } else {
                    self.ui.pretty(
                        &format!(
                            "[exit 0] completed in {} turns (session {})",
                            turn, sctx.session_id
                        ),
                        &format!(
                            "\n{}",
                            self.ui.paint(
                                "1;32",
                                &format!(
                                    "✓ Completed in {} turn(s) · session {}",
                                    turn, sctx.session_id
                                )
                            )
                        ),
                    );
                }
                return Ok(RunOutcome::new(
                    &sctx.session_id,
                    "completed",
                    EXIT_OK,
                    seq,
                    Some(resp.text),
                    None,
                ));
            }

            // Assistant requested tools.
            sctx.messages.push(ChatMessage::assistant(
                if resp.text.is_empty() {
                    None
                } else {
                    Some(resp.text.clone())
                },
                resp.tool_calls.clone(),
            ));
            for tc in &resp.tool_calls {
                self.ui.pretty(
                    &format!(
                        "[assistant] tool_call {} {}",
                        tc.name,
                        truncate(&tc.arguments, 200)
                    ),
                    "",
                );
            }
            // Loop back: pending tool calls will be validated & executed.
        }
    }

    fn session_prompt(&self, sctx: &SessionCtx) -> String {
        sctx.messages
            .iter()
            .find(|m| m.role == Role::User)
            .and_then(|m| m.content.clone())
            .unwrap_or_default()
    }

    /// Tool calls from the last assistant message that do not yet have tool results.
    fn pending_tool_calls(&self, sctx: &SessionCtx) -> Vec<ToolCall> {
        // Find the last assistant message with tool calls.
        let Some(idx) = sctx
            .messages
            .iter()
            .rposition(|m| m.role == Role::Assistant && !m.tool_calls.is_empty())
        else {
            return Vec::new();
        };
        // If a later assistant message exists (i.e., loop already advanced), nothing is pending.
        if sctx.messages[idx + 1..]
            .iter()
            .any(|m| m.role == Role::Assistant)
        {
            return Vec::new();
        }
        let answered: HashSet<&str> = sctx.messages[idx + 1..]
            .iter()
            .filter(|m| m.role == Role::Tool)
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        sctx.messages[idx]
            .tool_calls
            .iter()
            .filter(|tc| !answered.contains(tc.id.as_str()))
            .cloned()
            .collect()
    }

    async fn execute_pending(
        &self,
        sm: &mut StateMachine,
        sctx: &mut SessionCtx,
        pending: &[ToolCall],
        ctx_tools: &ToolContext,
    ) -> Result<ToolPhaseOutcome> {
        let seq = sctx.turn_seq;
        for tc in pending {
            if self.cancel.is_cancelled() {
                return Ok(ToolPhaseOutcome::Cancelled);
            }
            sm.transition_via(State::ToolValidating)?;

            // ---- Schema validation gate ---------------------------------
            let schema = self.registry.get(&tc.name).map(|t| t.parameters_schema());
            let parsed: std::result::Result<Value, String> =
                match serde_json::from_str::<Value>(&tc.arguments) {
                    Ok(v) => Ok(v),
                    Err(e) => Err(format!("arguments are not valid JSON: {}", e)),
                };
            let validation_err: Option<String> = match (&parsed, &schema) {
                (_, None) if !tc.name.starts_with("mcp__") => {
                    Some(format!("unknown tool `{}`", tc.name))
                }
                (Err(e), _) => Some(e.clone()),
                (Ok(v), Some(s)) => {
                    let errs = crate::schema::validate(s, v);
                    if errs.is_empty() {
                        None
                    } else {
                        Some(
                            errs.iter()
                                .map(|e| e.to_string())
                                .collect::<Vec<_>>()
                                .join("; "),
                        )
                    }
                }
                _ => None,
            };

            if let Some(err) = validation_err {
                sctx.validation_retries += 1;
                self.append_event(
                    &sctx.session_id,
                    Some(seq),
                    EV_TOOL_VALIDATING,
                    Some(&tc.id),
                    Some("fail"),
                    json!({"tool": tc.name, "error": err}),
                )?;
                self.ui.line(&format!(
                    "[schema gate] invalid arguments for {} → tool NOT executed (retry {}/2): {}",
                    tc.name, sctx.validation_retries, err
                ));
                if sctx.validation_retries > 2 {
                    self.append_event(
                        &sctx.session_id,
                        Some(seq),
                        EV_TOOL_FAILED,
                        Some(&tc.id),
                        Some("schema_retry_exhausted"),
                        json!({"tool": tc.name, "error": err}),
                    )?;
                    return Ok(ToolPhaseOutcome::Failed {
                        message: format!("schema validation failed 3 times in a row: {}", err),
                        code: 1,
                    });
                }
                self.append_event(
                    &sctx.session_id,
                    Some(seq),
                    EV_TOOL_RETRY,
                    Some(&tc.id),
                    Some(&format!("retry_{}", sctx.validation_retries)),
                    json!({"tool": tc.name, "error": err}),
                )?;
                sctx.messages.push(ChatMessage::tool_result(
                    tc.id.clone(),
                    json!({
                        "error": "VALIDATION_ERROR",
                        "tool": tc.name,
                        "details": err,
                        "hint": "Fix the arguments so they match the tool JSON Schema, then call the tool again."
                    })
                    .to_string(),
                ));
                // Back to LLM streaming so it can correct itself.
                sm.transition_via(State::LlmStreaming)?;
                continue;
            }
            sctx.validation_retries = 0;
            self.append_event(
                &sctx.session_id,
                Some(seq),
                EV_TOOL_VALIDATING,
                Some(&tc.id),
                Some("pass"),
                json!({"tool": tc.name}),
            )?;

            let args = parsed.unwrap_or_else(|_| json!({}));

            // ---- Idempotency: never re-execute a completed tool call -------
            if let Some(rec) = self.store.get_tool_call(&sctx.session_id, &tc.id)? {
                if rec.status == "completed" {
                    if let Some(result) = rec.result {
                        let content = result
                            .get("content")
                            .and_then(|c| c.as_str())
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| serde_json::to_string(&result).unwrap_or_default());
                        sctx.messages
                            .push(ChatMessage::tool_result(tc.id.clone(), content));
                        sctx.completed_calls.insert(tc.id.clone());
                        self.ui.line(&format!(
                            "[idempotent] skipping already-completed tool call {}",
                            tc.id
                        ));
                        sm.transition_via(State::LlmStreaming)?;
                        continue;
                    }
                }
            }

            // ---- Approval gate ---------------------------------------------
            let command = args.get("command").and_then(|v| v.as_str());
            let perm = permission_for(
                self.config.mode,
                &tc.name,
                command,
                &self.config.command.allowlist,
            );
            if perm == Permission::Prompt {
                let summary = self.approval_summary(&tc.name, &args);
                let note = format!("[approval] requesting confirmation for {}", tc.name);
                self.ui.step(
                    UiEvent::Metrics {
                        kind: "approval.requested".into(),
                        data: json!({"tool": tc.name}),
                    },
                    &note,
                    &note,
                );
                self.append_event(
                    &sctx.session_id,
                    Some(seq),
                    EV_APPROVAL_REQUESTED,
                    Some(&tc.id),
                    Some("pending"),
                    json!({"tool": tc.name, "summary": summary, "mode": self.config.mode.to_string()}),
                )?;
                let req = ApprovalRequest {
                    tool: tc.name.clone(),
                    tool_call_id: tc.id.clone(),
                    mode: self.config.mode.to_string(),
                    summary: summary.clone(),
                    ambiguous_after_crash: false,
                };
                let decision = self.approver.approve(&req).await;
                if self.cancel.is_cancelled() {
                    return Ok(ToolPhaseOutcome::Cancelled);
                }
                if decision == ApprovalDecision::Denied {
                    self.append_event(
                        &sctx.session_id,
                        Some(seq),
                        EV_APPROVAL_DENIED,
                        Some(&tc.id),
                        Some("denied"),
                        json!({"tool": tc.name}),
                    )?;
                    self.store
                        .tool_call_started(&tc.id, &sctx.session_id, seq, &tc.name, &args)?;
                    self.store.tool_call_failed(
                        &sctx.session_id,
                        &tc.id,
                        &json!({"error": "approval denied"}),
                    )?;
                    return Ok(ToolPhaseOutcome::Failed {
                        message: format!("approval denied for tool `{}`", tc.name),
                        code: EXIT_SECURITY,
                    });
                }
                self.append_event(
                    &sctx.session_id,
                    Some(seq),
                    EV_APPROVAL_GRANTED,
                    Some(&tc.id),
                    Some("ok"),
                    json!({"tool": tc.name}),
                )?;
            }

            // ---- Execute ----------------------------------------------------
            sm.transition_via(State::ToolRunning)?;
            self.store
                .tool_call_started(&tc.id, &sctx.session_id, seq, &tc.name, &args)?;
            self.append_event(
                &sctx.session_id,
                Some(seq),
                EV_TOOL_STARTED,
                Some(&tc.id),
                Some("started"),
                json!({"tool": tc.name, "arguments": args}),
            )?;
            self.ui.step(
                UiEvent::ToolStarted {
                    name: tc.name.clone(),
                    summary: summarize_args(&tc.name, &tc.arguments),
                },
                &format!(
                    "[tool] running {} {}",
                    tc.name,
                    truncate(&tc.arguments, 160)
                ),
                &format!(
                    "  {} {}  {}",
                    self.ui.paint("33", "▸"),
                    self.ui.paint("1", &tc.name),
                    self.ui.paint("2", &summarize_args(&tc.name, &tc.arguments))
                ),
            );
            self.otlp.export_span(
                "tool.execution",
                json!({"session_id": sctx.session_id, "tool": tc.name, "tool_call_id": tc.id}),
                &self.redactor,
            );

            let started = now_millis();
            let exec_result: std::result::Result<String, HarnessError> =
                if let Some(tool) = self.registry.get(&tc.name) {
                    tool.execute(ctx_tools, args.clone()).await
                } else if tc.name.starts_with("mcp__") {
                    self.mcp.call(&tc.name, args.clone()).await
                } else {
                    Err(HarnessError::Tool(format!("unknown tool `{}`", tc.name)))
                };
            let elapsed_ms = (now_millis() - started).max(0) as u64;

            match exec_result {
                Ok(output) => {
                    // Cancellation raised by run_command is a graceful cancel, not a tool failure.
                    if let Ok(v) = serde_json::from_str::<Value>(&output) {
                        if v.get("cancelled")
                            .and_then(|c| c.as_bool())
                            .unwrap_or(false)
                        {
                            self.append_event(
                                &sctx.session_id,
                                Some(seq),
                                EV_TOOL_FAILED,
                                Some(&tc.id),
                                Some("cancelled"),
                                json!({"tool": tc.name}),
                            )?;
                            self.store.tool_call_failed(
                                &sctx.session_id,
                                &tc.id,
                                &json!({"error": "cancelled"}),
                            )?;
                            return Ok(ToolPhaseOutcome::Cancelled);
                        }
                    }
                    let safe_output = self.redactor.redact(&output);
                    let hash = sha256_hex(safe_output.as_bytes());
                    self.store.tool_call_completed(
                        &sctx.session_id,
                        &tc.id,
                        &json!({"content": safe_output}),
                        &hash,
                    )?;
                    sctx.completed_calls.insert(tc.id.clone());
                    // Check result payloads for command exit codes for audit.
                    let mut extra =
                        json!({"tool": tc.name, "sha256": hash, "duration_ms": elapsed_ms});
                    if tc.name == "run_command" {
                        if let Ok(v) = serde_json::from_str::<Value>(&safe_output) {
                            extra["exit_code"] = v.get("exit_code").cloned().unwrap_or(Value::Null);
                            extra["timed_out"] = v.get("timed_out").cloned().unwrap_or(Value::Null);
                        }
                    }
                    self.append_event(
                        &sctx.session_id,
                        Some(seq),
                        EV_TOOL_COMPLETED,
                        Some(&tc.id),
                        Some("completed"),
                        extra.clone(),
                    )?;
                    // Audit event for mutating tools (PRD §4.4).
                    if self.registry.is_mutating(&tc.name) {
                        self.append_event(
                            &sctx.session_id,
                            Some(seq),
                            EV_TOOL_MUTATING_EXECUTED,
                            Some(&tc.id),
                            Some("ok"),
                            json!({
                                "actor": "agent",
                                "mode": self.config.mode.to_string(),
                                "tool": tc.name,
                                "arguments": args,
                                "sha256": hash,
                                "status": "ok",
                            }),
                        )?;
                    }
                    self.ui.step(
                        UiEvent::ToolFinished {
                            name: tc.name.clone(),
                            ok: true,
                            ms: elapsed_ms,
                            detail: String::new(),
                        },
                        &format!(
                            "[tool] {} ok ({} ms, sha256:{})",
                            tc.name,
                            elapsed_ms,
                            &hash[..12.min(hash.len())]
                        ),
                        &format!(
                            "    {}",
                            self.ui.paint("32", &format!("✓ ok · {} ms", elapsed_ms))
                        ),
                    );
                    sctx.messages
                        .push(ChatMessage::tool_result(tc.id.clone(), safe_output));
                }
                Err(e) => {
                    let class = e.class();
                    let is_security = matches!(e, HarnessError::Security { .. });
                    let msg = self.redactor.redact(&e.to_string());
                    if is_security {
                        self.append_event(
                            &sctx.session_id,
                            Some(seq),
                            EV_SECURITY_VIOLATION,
                            Some(&tc.id),
                            Some("blocked"),
                            json!({"tool": tc.name, "error": msg}),
                        )?;
                    }
                    self.append_event(
                        &sctx.session_id,
                        Some(seq),
                        EV_TOOL_FAILED,
                        Some(&tc.id),
                        Some(if is_security { "security" } else { "error" }),
                        json!({"tool": tc.name, "error": msg, "exit_code": e.exit_code()}),
                    )?;
                    if self.registry.is_mutating(&tc.name) {
                        self.append_event(
                            &sctx.session_id,
                            Some(seq),
                            EV_TOOL_MUTATING_EXECUTED,
                            Some(&tc.id),
                            Some("error"),
                            json!({
                                "actor": "agent",
                                "mode": self.config.mode.to_string(),
                                "tool": tc.name,
                                "arguments": args,
                                "status": "error",
                                "error": msg,
                            }),
                        )?;
                    }
                    self.store.tool_call_failed(
                        &sctx.session_id,
                        &tc.id,
                        &json!({"error": msg}),
                    )?;

                    // In interactive chat a blocked tool call (e.g. a path outside
                    // the workspace) is enforced and audited above, but must not
                    // kill the session: report the refusal to the model and let it
                    // recover. Non-interactive `run` keeps the strict fail-fast
                    // behaviour (exit code 5).
                    let class = if sctx.chat && is_security {
                        crate::error::ToolErrorClass::Recoverable
                    } else {
                        class
                    };
                    match class {
                        crate::error::ToolErrorClass::Fatal => {
                            self.ui.emit(UiEvent::ToolFinished {
                                name: tc.name.clone(),
                                ok: false,
                                ms: elapsed_ms,
                                detail: truncate(&msg, 200),
                            });
                            return Ok(ToolPhaseOutcome::Failed {
                                message: format!("fatal tool error ({}): {}", tc.name, msg),
                                code: e.exit_code(),
                            });
                        }
                        crate::error::ToolErrorClass::Recoverable => {
                            let short =
                                msg.strip_prefix("recoverable tool error: ").unwrap_or(&msg);
                            self.ui.step(
                                UiEvent::ToolFinished {
                                    name: tc.name.clone(),
                                    ok: false,
                                    ms: elapsed_ms,
                                    detail: truncate(short, 200),
                                },
                                &format!("[tool] {} failed (recoverable): {}", tc.name, msg),
                                &format!(
                                    "    {}",
                                    self.ui.paint(
                                        "33",
                                        &format!(
                                            "✗ {} — the agent will retry",
                                            truncate(short, 160)
                                        )
                                    )
                                ),
                            );
                            sctx.messages.push(ChatMessage::tool_result(
                                tc.id.clone(),
                                json!({"error": msg, "recoverable": true}).to_string(),
                            ));
                        }
                    }
                }
            }

            // ---- Checkpoint after every tool call ---------------------------
            sm.transition_via(State::Checkpointing)?;
            self.checkpoint(sm, sctx, State::Checkpointing)?;
        }
        Ok(ToolPhaseOutcome::Continue)
    }

    fn approval_summary(&self, tool: &str, args: &Value) -> String {
        match tool {
            "apply_patch" => {
                let diff = args.get("diff").and_then(|v| v.as_str()).unwrap_or("");
                format!("apply_patch: {}", describe_patch_targets(diff))
            }
            "run_command" => {
                let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                format!("run_command: `{}`", self.redactor.redact(cmd))
            }
            _ => format!("{} {}", tool, truncate(&args.to_string(), 200)),
        }
    }

    // ------------------------------------------------------------------ checkpoints

    fn checkpoint(&self, sm: &mut StateMachine, sctx: &SessionCtx, state: State) -> Result<()> {
        let _ = sm;
        let state_name = state.as_str();
        let snapshot = json!({
            "state": state_name,
            "turn": sctx.turn,
            "turn_seq": sctx.turn_seq,
            "episode": sctx.episode,
            "chat": sctx.chat,
            "current_prompt": sctx.current_prompt,
            "history": sctx.messages,
            "completed_tool_calls": sctx.completed_calls.iter().cloned().collect::<Vec<_>>(),
            "validation_retries": sctx.validation_retries,
            "usage": self.router.usage(),
            "final_answer": sctx.final_answer,
        });
        let safe_snapshot = self.redactor.redact_json(&snapshot);
        let hash_src = serde_json::to_string(&json!({
            "turn": sctx.turn_seq,
            "episode": sctx.episode,
            "completed": sctx.completed_calls.len(),
            "messages": sctx.messages.len(),
        }))
        .unwrap_or_default();
        let state_hash = sha256_hex(hash_src.as_bytes());
        self.append_event(
            &sctx.session_id,
            Some(sctx.turn_seq),
            EV_CHECKPOINT_SAVED,
            None,
            Some("ok"),
            json!({"state": state_name, "turn": sctx.turn_seq, "episode": sctx.episode, "state_hash": state_hash}),
        )?;
        self.store.save_checkpoint(
            &sctx.session_id,
            Some(sctx.turn_seq),
            state_name,
            &safe_snapshot,
            &state_hash,
        )?;
        Ok(())
    }

    // ------------------------------------------------------------------ terminal states

    async fn finish_cancelled(
        &self,
        sm: &mut StateMachine,
        sctx: &mut SessionCtx,
    ) -> Result<RunOutcome> {
        let _ = sm.transition_via(State::Cancelled);
        self.append_event(
            &sctx.session_id,
            Some(sctx.turn_seq),
            EV_SESSION_CANCELLED,
            None,
            Some("cancelled"),
            json!({"exit_code": EXIT_CANCELLED, "grace_ms": self.config.timeouts.cancel_grace_ms, "episode": sctx.episode}),
        )?;
        let _ = self.checkpoint(sm, sctx, State::Checkpointing);
        let status = if sctx.chat {
            "awaiting_input"
        } else {
            "cancelled"
        };
        self.store.update_session_status(&sctx.session_id, status)?;
        self.ui.step(
            UiEvent::Cancelled,
            &format!(
                "[exit 3] cancelled gracefully (session {})",
                sctx.session_id
            ),
            &format!(
                "\n{}",
                self.ui.paint(
                    "1;33",
                    &format!("■ Turn cancelled gracefully · session {}", sctx.session_id)
                )
            ),
        );
        Ok(RunOutcome::new(
            &sctx.session_id,
            "cancelled",
            EXIT_CANCELLED,
            sctx.turn_seq,
            None,
            Some("cancelled".into()),
        ))
    }

    async fn finish_failed(
        &self,
        sm: &mut StateMachine,
        sctx: &mut SessionCtx,
        message: &str,
        code: i32,
    ) -> Result<RunOutcome> {
        let _ = sm.transition_via(State::Failed);
        let msg = self.redactor.redact(message);
        self.append_event(
            &sctx.session_id,
            Some(sctx.turn_seq),
            EV_SESSION_FAILED,
            None,
            Some("fatal"),
            json!({"error": msg, "exit_code": code, "episode": sctx.episode}),
        )?;
        let _ = self.checkpoint(sm, sctx, State::Checkpointing);
        let status = if sctx.chat {
            "awaiting_input"
        } else {
            "failed"
        };
        self.store.update_session_status(&sctx.session_id, status)?;
        self.ui.step(
            UiEvent::Failed {
                code,
                message: msg.clone(),
            },
            &format!("[exit {}] {}", code, msg),
            &format!(
                "\n{}",
                self.ui
                    .paint("1;31", &format!("✗ Stopped (exit {}): {}", code, msg))
            ),
        );
        Ok(RunOutcome::new(
            &sctx.session_id,
            "failed",
            code,
            sctx.turn_seq,
            None,
            Some(msg),
        ))
    }
}

enum ToolPhaseOutcome {
    Continue,
    Cancelled,
    Failed { message: String, code: i32 },
}

/// Insert a tool result message right after the assistant message that
/// requested the tool call (and after any sibling results), preserving
/// conversation order.
fn insert_tool_result(messages: &mut Vec<ChatMessage>, tool_call_id: &str, content: String) {
    let pos = messages.iter().position(|m| {
        m.role == Role::Assistant && m.tool_calls.iter().any(|tc| tc.id == tool_call_id)
    });
    match pos {
        Some(i) => {
            let mut ins = i + 1;
            while ins < messages.len() && messages[ins].role == Role::Tool {
                ins += 1;
            }
            messages.insert(
                ins,
                ChatMessage::tool_result(tool_call_id.to_string(), content),
            );
        }
        None => messages.push(ChatMessage::tool_result(tool_call_id.to_string(), content)),
    }
}

/// First user message in a conversation history.
fn first_user_prompt(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .find(|m| m.role == Role::User)
        .and_then(|m| m.content.clone())
        .unwrap_or_default()
}

/// One-line, human-friendly description of a tool call's arguments.
pub fn summarize_args(tool: &str, raw: &str) -> String {
    let one_line = |t: &str| truncate(&t.split_whitespace().collect::<Vec<_>>().join(" "), 110);
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if tool == "apply_patch" {
            if let Some(d) = v.get("diff").and_then(|d| d.as_str()) {
                return one_line(&describe_patch_targets(d));
            }
        }
        for key in ["command", "path", "query", "pattern", "url", "name"] {
            if let Some(t) = v.get(key).and_then(|t| t.as_str()) {
                return one_line(t);
            }
        }
        if v.as_object().map(|o| o.is_empty()).unwrap_or(false) {
            return String::new();
        }
    }
    one_line(raw)
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n).collect();
        out.push('…');
        out
    }
}

/// Convenience helper used by tests/CLI: run a single sandboxed command
/// (re-exported for the replay live mode).
pub async fn run_command_for_replay(
    command: &str,
    cwd: &Path,
    timeout_secs: u64,
    max_bytes: usize,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> Result<Value> {
    run_command_sandboxed(command, cwd, timeout_secs, max_bytes, redactor, cancel).await
}

/// Full persisted state of one session.
pub type SessionBundle = (
    SessionRecord,
    Vec<EventRecord>,
    Vec<LlmTraceRecord>,
    Vec<ToolCallRecord>,
    Vec<CheckpointRecord>,
);

/// Load an existing session's full data for `replay`.
pub fn load_session_bundle(store: &Store, session_id: &str) -> Result<SessionBundle> {
    let session = store
        .get_session(session_id)?
        .ok_or_else(|| HarnessError::Usage(format!("session '{}' not found", session_id)))?;
    Ok((
        session,
        store.list_events(session_id)?,
        store.list_llm_traces(session_id)?,
        store.list_tool_calls(session_id)?,
        store.list_checkpoints(session_id)?,
    ))
}

/// The fallback provider is only wired in when it can actually be used:
/// `mock` needs no credentials; remote providers need their API key env var set.
pub fn usable_fallback(config: &Config) -> Option<&crate::config::ProviderConfig> {
    config.fallback_provider.as_ref().filter(|f| {
        f.kind == crate::config::ProviderKind::Mock || crate::config::resolve_api_key(f).is_some()
    })
}

/// Helper to construct a router for tests without spinning up a full Agent.
pub fn build_router(config: &Config) -> Arc<ModelRouter> {
    let req_timeout = Duration::from_millis(config.timeouts.request_timeout_ms);
    let idle = Duration::from_millis(config.timeouts.stream_idle_timeout_ms);
    let primary = build_provider(&config.provider, req_timeout, idle);
    let fallback = usable_fallback(config).map(|f| build_provider(f, req_timeout, idle));
    Arc::new(ModelRouter::new(
        primary,
        fallback,
        config.retry.clone(),
        config.budget.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_machine_accepts_documented_transitions() {
        let mut sm = StateMachine::new();
        sm.transition(State::Planning).unwrap();
        sm.transition(State::LlmStreaming).unwrap();
        sm.transition(State::ToolValidating).unwrap();
        sm.transition(State::ToolRunning).unwrap();
        sm.transition(State::Checkpointing).unwrap();
        sm.transition(State::Planning).unwrap();
        sm.transition(State::LlmStreaming).unwrap();
        sm.transition(State::Checkpointing).unwrap();
        sm.transition(State::Completed).unwrap();
        assert_eq!(sm.state(), State::Completed);
    }

    #[test]
    fn state_machine_rejects_illegal_transitions() {
        let mut sm = StateMachine::new();
        assert!(sm.transition(State::Completed).is_err());
        assert!(sm.transition(State::ToolRunning).is_err());
        let mut sm = StateMachine::from_state(State::Completed);
        assert!(sm.transition(State::Planning).is_err());
    }

    #[test]
    fn cancel_reachable_from_streaming_and_tool_running() {
        assert!(State::LlmStreaming.can_transition_to(State::Cancelled));
        assert!(State::ToolRunning.can_transition_to(State::Cancelled));
        assert!(State::ToolValidating.can_transition_to(State::Failed));
        assert!(!State::Completed.can_transition_to(State::Cancelled));
    }

    #[test]
    fn truncate_helper() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 5), "hello…");
    }
}
