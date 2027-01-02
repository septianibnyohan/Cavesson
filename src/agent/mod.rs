//! Agent loop driven by the formal state machine (PRD §7):
//! Idle → Planning → LlmStreaming → ToolValidating → ToolRunning →
//! Checkpointing → (Planning | Completed), with Cancelled / Failed sinks.
//!
//! Module layout:
//! - [`state`]: the formal [`StateMachine`] and legal transitions;
//! - [`approval`]: approval requests and [`Approver`] implementations;
//! - [`ui`]: terminal/JSON/markdown UI sink ([`Ui`], [`EventSink`]);
//! - [`cancel`]: [`CancelHandle`] for Ctrl+C-style cancellation;
//! - [`core`]: [`Agent`] construction and shared helpers;
//! - [`run`]: one-shot run entry points (`fresh` / `resume`);
//! - [`session`]: chat sessions, episodes and runtime switches;
//! - [`loop_`]: the main turn/tool loop and terminal states;
//! - [`status`]: OSC 7501 program-status reporting (Herdr agents list);
//! - [`checkpoint`]: checkpoint persistence;
//! - [`helpers`]: small loop helpers (`truncate`, `summarize_args`, ...);
//! - [`bundle`]: session bundle loading and router construction.

pub mod approval;
pub mod bundle;
pub mod cancel;
pub mod checkpoint;
mod core;
mod helpers;
mod loop_;
pub mod run;
pub mod session;
pub mod state;
pub mod status;
pub mod ui;

pub use approval::{
    ApprovalDecision, ApprovalRequest, Approver, AutoApprover, DenyApprover, InteractiveApprover,
};
pub use bundle::{
    build_router, load_session_bundle, run_command_for_replay, usable_fallback, SessionBundle,
};
pub use cancel::CancelHandle;
pub use helpers::summarize_args;
pub(crate) use helpers::{first_user_prompt, insert_tool_result, truncate, ToolPhaseOutcome};
pub use state::{State, StateMachine};
pub use ui::{EventSink, Ui};

use crate::config::Config;
use crate::error::Result;
use crate::llm::{ChatMessage, ModelRouter};
use crate::mcp::McpHub;
use crate::observe::OtlpExporter;
use crate::security::{SecretRedactor, WorkspaceJail};
use crate::store::*;
use crate::tools::{ToolContext, ToolRegistry};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

/// The agent runner: everything needed to execute prompts against a provider.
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
    /// OSC 7501 status reporter (terminal orchestrators like Herdr).
    pub status: Arc<status::StatusReporter>,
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
    pub(crate) fn new(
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

/// Per-session conversation state carried through the drive loop.
pub(crate) struct SessionCtx {
    pub session_id: String,
    /// Turns used inside the current episode (budget counter, resets per prompt).
    pub turn: u32,
    /// Monotonic turn sequence across the whole session (used as DB `turn_id`).
    pub turn_seq: u32,
    /// Episode (user prompt) index within a chat session (1-based).
    pub episode: u32,
    /// True for chat sessions: an episode finishing returns to `awaiting_input`
    /// instead of finalizing the session.
    pub chat: bool,
    /// Prompt of the active episode (used for memory retrieval).
    pub current_prompt: String,
    pub messages: Vec<ChatMessage>,
    pub completed_calls: HashSet<String>,
    pub validation_retries: u32,
    pub final_answer: Option<String>,
}
