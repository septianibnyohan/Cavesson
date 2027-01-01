//! [`Engine`] — the UI-agnostic driver behind the full-screen TUI and the
//! desktop GUI. It owns the [`Agent`] and one chat session;
//! front-ends only call [`Engine::submit`] with what the user typed (prompts
//! *and* `/commands`), [`Engine::cancel`] / [`Engine::resolve_approval`], and
//! render the [`UiEvent`]s delivered to their [`EventSink`].
//! `Engine` never touches a terminal, so it works under raw mode and inside a
//! webview process. Prompts run through the same agent-layer episode path as
//! every other front-end, so episode behaviour cannot drift.

use crate::agent::{Agent, Approver, AutoApprover, CancelHandle, EventSink, Ui};
use crate::config::{self, CliOverrides};
use crate::error::Result;
use crate::llm::{ChatMessage, Role};
use crate::observe;
use crate::store::{SessionRecord, Store};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::commands::{
    parse_slash, handle_slash, ApprovalChoice, ChannelApprover, ChatOptions, SlashAction,
    SLASH_COMMANDS,
};
use super::events::{EngineInfo, HistoryItem, UiEvent};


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
        // OSC 7501: the chat session is open and waiting for input (Herdr).
        agent.announce_idle();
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
