//! Chat sessions, episodes and runtime switches.

use crate::error::EXIT_OK;
use crate::error::HarnessError;
use crate::llm::{build_provider, ChatMessage, ModelRouter, Role};
use crate::memory::WorkingContext;
use crate::security::ApprovalMode;
use crate::agent::status::StatusState;
use crate::util::{random_id, sha256_hex};
use serde_json::json;
use std::time::Duration;
use super::*;

impl Agent {
    // ------------------------------------------------------------------ chat / episodes

    /// OSC 7501: an open chat session is waiting for input — report idle so
    /// terminal orchestrators (Herdr) list it right away.
    pub fn announce_idle(&self) {
        self.status.report(
            StatusState::Idle,
            None,
            crate::agent::status::APP_NAME,
            None,
            None,
        );
    }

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

        // OSC 7501: the episode is in flight.
        self.status.report(
            StatusState::Working,
            None,
            crate::agent::status::APP_NAME,
            Some(prompt),
            None,
        );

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
    pub(crate) async fn reconcile_inflight_tools(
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
}
