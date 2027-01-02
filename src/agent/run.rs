//! One-shot run entry points: fresh sessions and crash resume.

use super::*;
use crate::agent::status::StatusState;
use crate::error::HarnessError;
use crate::llm::{ChatMessage, Role};
use crate::util::random_id;
use serde_json::json;

impl Agent {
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

        // OSC 7501: the run is in flight.
        self.status.report(
            StatusState::Working,
            None,
            crate::agent::status::APP_NAME,
            Some(&opts.prompt),
            None,
        );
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
        // OSC 7501: the resumed run is in flight.
        self.status.report(
            StatusState::Working,
            None,
            crate::agent::status::APP_NAME,
            Some(&sctx.current_prompt),
            None,
        );
        self.drive(&mut sm, &mut sctx, max_turns).await
    }
}
