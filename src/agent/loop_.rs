//! Main agent loop: turn driving, tool execution and terminal states.

use super::*;
use crate::agent::status::{BlockedKind, StatusState};
use crate::engine::UiEvent;
use crate::error::{HarnessError, EXIT_BUDGET, EXIT_CANCELLED, EXIT_OK, EXIT_SECURITY};
use crate::llm::{to_tool_defs, ChatMessage, LlmRequest, Role, ToolCall};
use crate::memory::WorkingContext;
use crate::security::{permission_for, Permission};
use crate::tools::{describe_patch_targets, ToolContext};
use crate::util::{now_millis, sha256_hex};
use serde_json::{json, Value};
use std::collections::HashSet;

impl Agent {
    pub(crate) async fn drive(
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
                // OSC 7501: terminal state of the run — a chat session waits
                // for the next prompt (idle), a one-shot run is done.
                self.status.report(
                    if sctx.chat {
                        StatusState::Idle
                    } else {
                        StatusState::Done
                    },
                    None,
                    crate::agent::status::APP_NAME,
                    None,
                    None,
                );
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
                // OSC 7501: a tool needs the user's approval (Herdr shows "blocked").
                self.status.report(
                    StatusState::Blocked,
                    Some(BlockedKind::Permission),
                    crate::agent::status::APP_NAME,
                    Some(&summary),
                    None,
                );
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
                // Approval answered: the episode continues working.
                self.status.report(
                    StatusState::Working,
                    None,
                    crate::agent::status::APP_NAME,
                    None,
                    None,
                );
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
    async fn finish_cancelled(
        &self,
        sm: &mut StateMachine,
        sctx: &mut SessionCtx,
    ) -> Result<RunOutcome> {
        let _ = sm.transition_via(State::Cancelled);
        // OSC 7501: the run stopped (cancelled by the user).
        self.status.report(
            if sctx.chat {
                StatusState::Idle
            } else {
                StatusState::Done
            },
            None,
            crate::agent::status::APP_NAME,
            None,
            None,
        );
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
        // OSC 7501: the run stopped with an error.
        self.status.report(
            StatusState::Error,
            None,
            crate::agent::status::APP_NAME,
            None,
            Some(&msg),
        );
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
