//! Replay contract (PRD §8).
//!
//! * `mock` (default): zero network, zero repo mutation. Reconstructs every
//!   turn from the SQLite trace, re-verifies SHA-256 output hashes and
//!   normalizes timestamps so ordering is 100% deterministic.
//! * `live`: explicitly warns that side effects may occur, re-issues the
//!   recorded LLM requests against the configured provider and diffs the
//!   fresh responses against the recorded trace.

use crate::agent::{load_session_bundle, run_command_for_replay};
use crate::error::{HarnessError, Result, EXIT_HASH_MISMATCH};
use crate::llm::{ChatMessage, LlmRequest, ModelRouter, ToolDef};
use crate::security::SecretRedactor;
use crate::store::{EventRecord, LlmTraceRecord, Store, ToolCallRecord};
use crate::util::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayMode {
    Mock,
    Live,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashCheck {
    pub tool_call_id: String,
    pub tool_name: String,
    pub expected: String,
    pub actual: String,
    pub matched: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayedTurn {
    pub turn: u32,
    /// Normalized logical timestamp (turn index — timestamps are not replayed).
    pub logical_time: u32,
    pub assistant_text: String,
    pub tool_calls: Vec<ReplayedToolCall>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayedToolCall {
    pub tool_call_id: String,
    pub tool_name: String,
    pub arguments: Value,
    pub status: String,
    pub output: Option<Value>,
    pub output_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayReport {
    pub session_id: String,
    pub mode: String,
    pub turns: Vec<ReplayedTurn>,
    pub hash_checks: Vec<HashCheck>,
    pub verified: bool,
    pub network_calls: u32,
    pub repo_mutations: u32,
    /// Live-mode diffs between recorded and fresh responses.
    pub diffs: Vec<String>,
    pub exit_code: i32,
}

impl ReplayReport {
    pub fn summary(&self) -> String {
        format!(
            "replay [{}] session {}: {} turns reconstructed, {}/{} hashes matched, network_calls={}, repo_mutations={}",
            self.mode,
            self.session_id,
            self.turns.len(),
            self.hash_checks.iter().filter(|h| h.matched).count(),
            self.hash_checks.len(),
            self.network_calls,
            self.repo_mutations
        )
    }
}

/// Offline deterministic replay from the SQLite trace.
pub fn replay_mock(store: &Store, session_id: &str, verify_hash: bool) -> Result<ReplayReport> {
    let (_session, _events, traces, tool_calls, _checkpoints) =
        load_session_bundle(store, session_id)?;
    let by_id: std::collections::HashMap<&str, &ToolCallRecord> = tool_calls
        .iter()
        .map(|t| (t.tool_call_id.as_str(), t))
        .collect();

    let mut turns: Vec<ReplayedTurn> = Vec::new();
    let mut hash_checks: Vec<HashCheck> = Vec::new();

    for tr in &traces {
        let response = tr.response.clone().unwrap_or(Value::Null);
        let text = response
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();
        let mut tcs: Vec<ReplayedToolCall> = Vec::new();
        if let Some(arr) = response.get("tool_calls").and_then(|t| t.as_array()) {
            for tc in arr {
                let id = tc
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let name = tc
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let raw_args = tc.get("arguments").and_then(|v| v.as_str()).unwrap_or("{}");
                let arguments: Value = serde_json::from_str(raw_args).unwrap_or(Value::Null);
                let rec = by_id.get(id.as_str()).copied();
                let status = rec
                    .map(|r| r.status.clone())
                    .unwrap_or_else(|| "missing".into());
                let output = rec.and_then(|r| r.result.clone());
                let expected_hash = rec.and_then(|r| r.output_hash.clone());
                // Recompute the SHA-256 over the stored output.
                if let (Some(exp), Some(out)) = (&expected_hash, &output) {
                    let content = out
                        .get("content")
                        .and_then(|c| c.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| serde_json::to_string(out).unwrap_or_default());
                    let actual = sha256_hex(content.as_bytes());
                    let matched = &actual == exp;
                    hash_checks.push(HashCheck {
                        tool_call_id: id.clone(),
                        tool_name: name.clone(),
                        expected: exp.clone(),
                        actual,
                        matched,
                    });
                } else if let Some(exp) = &expected_hash {
                    // Hash exists but output is missing: cannot verify.
                    hash_checks.push(HashCheck {
                        tool_call_id: id.clone(),
                        tool_name: name.clone(),
                        expected: exp.clone(),
                        actual: "<missing>".into(),
                        matched: false,
                    });
                }
                tcs.push(ReplayedToolCall {
                    tool_call_id: id,
                    tool_name: name,
                    arguments,
                    status,
                    output,
                    output_sha256: expected_hash,
                });
            }
        }
        turns.push(ReplayedTurn {
            turn: tr.turn_id,
            // Deterministic normalized timestamp: logical turn order only.
            logical_time: tr.turn_id,
            assistant_text: text,
            tool_calls: tcs,
            provider: tr.provider.clone(),
            model: tr.model.clone(),
            input_tokens: tr.input_tokens,
            output_tokens: tr.output_tokens,
        });
    }
    turns.sort_by_key(|t| t.turn);

    let verified = hash_checks.iter().all(|h| h.matched);
    if verify_hash && !verified {
        let bad: Vec<String> = hash_checks
            .iter()
            .filter(|h| !h.matched)
            .map(|h| {
                format!(
                    "{} ({}): expected {} actual {}",
                    h.tool_call_id, h.tool_name, h.expected, h.actual
                )
            })
            .collect();
        return Err(HarnessError::HashMismatch(format!(
            "replay hash verification failed for session {}: {}",
            session_id,
            bad.join("; ")
        )));
    }

    Ok(ReplayReport {
        session_id: session_id.to_string(),
        mode: "mock".into(),
        turns,
        hash_checks,
        verified,
        network_calls: 0,
        repo_mutations: 0,
        diffs: vec![],
        exit_code: if verified || !verify_hash {
            0
        } else {
            EXIT_HASH_MISMATCH
        },
    })
}

/// Live replay: re-issue recorded LLM requests and diff against the trace.
pub async fn replay_live(
    store: &Store,
    session_id: &str,
    router: Arc<ModelRouter>,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> Result<ReplayReport> {
    let (_session, _events, traces, tool_calls, _checkpoints) =
        load_session_bundle(store, session_id)?;
    let mut turns = Vec::new();
    let mut diffs = Vec::new();
    let mut network_calls = 0u32;

    for tr in &traces {
        let recorded = tr.response.clone().unwrap_or(Value::Null);
        let recorded_text = recorded
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string();

        // Rebuild the recorded request from the trace.
        let req: LlmRequest = match serde_json::from_value::<RecordedRequest>(tr.request.clone()) {
            Ok(rr) => LlmRequest {
                model: rr.model,
                messages: rr.messages,
                tools: rr
                    .tools
                    .into_iter()
                    .map(|t| ToolDef {
                        name: t.name,
                        description: t.description,
                        parameters: t.parameters,
                    })
                    .collect(),
                max_output_tokens: rr.max_output_tokens,
                temperature: rr.temperature,
            },
            Err(e) => {
                diffs.push(format!(
                    "turn {}: cannot decode recorded request: {}",
                    tr.turn_id, e
                ));
                continue;
            }
        };

        network_calls += 1;
        let fresh = router
            .complete(&req, cancel, &|_| {})
            .await
            .map_err(|e| HarnessError::Fatal(format!("live replay request failed: {}", e)))?;
        let fresh_text = fresh.text.clone();
        if fresh_text.trim() != recorded_text.trim() {
            diffs.push(format!(
                "turn {}: assistant text differs\n  recorded: {}\n  live:     {}",
                tr.turn_id,
                truncate(&redactor.redact(&recorded_text), 200),
                truncate(&redactor.redact(&fresh_text), 200)
            ));
        }
        let recorded_tool_names: Vec<String> = recorded
            .get("tool_calls")
            .and_then(|t| t.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        x.get("name")
                            .and_then(|n| n.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        let fresh_tool_names: Vec<String> =
            fresh.tool_calls.iter().map(|t| t.name.clone()).collect();
        if recorded_tool_names != fresh_tool_names {
            diffs.push(format!(
                "turn {}: tool calls differ (recorded {:?}, live {:?})",
                tr.turn_id, recorded_tool_names, fresh_tool_names
            ));
        }

        let mut tcs = Vec::new();
        for tc in fresh.tool_calls.iter() {
            tcs.push(ReplayedToolCall {
                tool_call_id: tc.id.clone(),
                tool_name: tc.name.clone(),
                arguments: serde_json::from_str(&tc.arguments).unwrap_or(Value::Null),
                status: "live".into(),
                output: None,
                output_sha256: None,
            });
        }
        turns.push(ReplayedTurn {
            turn: tr.turn_id,
            logical_time: tr.turn_id,
            assistant_text: redactor.redact(&fresh_text),
            tool_calls: tcs,
            provider: Some(router.primary().kind().to_string()),
            model: Some(fresh.model.clone()),
            input_tokens: Some(fresh.input_tokens as i64),
            output_tokens: Some(fresh.output_tokens as i64),
        });
    }

    // Tool-call hash checks still apply to recorded outputs.
    let hash_checks: Vec<HashCheck> = tool_calls
        .iter()
        .filter_map(|rec| {
            let exp = rec.output_hash.clone()?;
            let out = rec.result.clone()?;
            let content = out
                .get("content")
                .and_then(|c| c.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| serde_json::to_string(&out).unwrap_or_default());
            let actual = sha256_hex(content.as_bytes());
            Some(HashCheck {
                tool_call_id: rec.tool_call_id.clone(),
                tool_name: rec.tool_name.clone(),
                expected: exp,
                actual: actual.clone(),
                matched: actual == rec.output_hash.clone().unwrap_or_default(),
            })
        })
        .collect();

    Ok(ReplayReport {
        session_id: session_id.to_string(),
        mode: "live".into(),
        turns,
        verified: hash_checks.iter().all(|h| h.matched),
        hash_checks,
        network_calls,
        repo_mutations: 0,
        diffs,
        exit_code: 0,
    })
}

#[derive(Debug, Deserialize)]
struct RecordedRequest {
    #[serde(default)]
    model: String,
    #[serde(default)]
    messages: Vec<ChatMessage>,
    #[serde(default)]
    tools: Vec<RecordedTool>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
    #[serde(default)]
    temperature: Option<f32>,
}

#[derive(Debug, Deserialize)]
struct RecordedTool {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    parameters: Value,
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// Normalize events for deterministic comparison (drops volatile timestamps).
pub fn normalize_events(events: &[EventRecord]) -> Vec<Value> {
    events
        .iter()
        .map(|e| {
            let mut payload = e.payload.clone();
            if let Some(o) = payload.as_object_mut() {
                o.remove("duration_ms");
                o.remove("timestamp");
            }
            serde_json::json!({
                "seq": e.seq_id,
                "turn": e.turn_id,
                "type": e.event_type,
                "tool_call_id": e.tool_call_id,
                "status": e.status,
                "payload": payload,
            })
        })
        .collect()
}

/// Normalize a trace for comparison.
pub fn normalize_trace(t: &LlmTraceRecord) -> Value {
    serde_json::json!({
        "turn": t.turn_id,
        "provider": t.provider,
        "model": t.model,
        "input_tokens": t.input_tokens,
        "output_tokens": t.output_tokens,
        "text": t.response.as_ref().and_then(|r| r.get("text")).cloned().unwrap_or(Value::Null),
    })
}

/// Helper for live mode: re-run a recorded command tool against the repo.
pub async fn rerun_command_tool(
    command: &str,
    repo_root: &std::path::Path,
    timeout_secs: u64,
    max_bytes: usize,
    redactor: &SecretRedactor,
) -> Result<Value> {
    run_command_for_replay(
        command,
        repo_root,
        timeout_secs,
        max_bytes,
        redactor,
        &CancellationToken::new(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store as S, EV_SESSION_COMPLETED, EV_SESSION_STARTED};
    use serde_json::json;

    fn seed(store: &S) {
        store
            .create_session(
                "ses_test",
                "rh",
                "/repo",
                "safe",
                "fix test",
                Some("mock"),
                Some("m"),
                6,
            )
            .unwrap();
        store
            .append_event(
                "ses_test",
                Some(0),
                EV_SESSION_STARTED,
                None,
                Some("running"),
                &json!({}),
            )
            .unwrap();
        let trace1 = store
            .insert_llm_trace(
                "ses_test",
                1,
                Some("mock"),
                Some("m"),
                &json!({"messages": []}),
            )
            .unwrap();
        store.complete_llm_trace(trace1, &json!({
            "text": "let me look",
            "tool_calls": [{"id": "tc1", "name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}]
        }), Some(5), Some(1), Some(10), Some(5)).unwrap();
        store
            .tool_call_started("tc1", "ses_test", 1, "read_file", &json!({"path": "a.txt"}))
            .unwrap();
        let content = "hello";
        store
            .tool_call_completed(
                "ses_test",
                "tc1",
                &json!({"content": content}),
                &sha256_hex(content.as_bytes()),
            )
            .unwrap();
        let trace2 = store
            .insert_llm_trace(
                "ses_test",
                2,
                Some("mock"),
                Some("m"),
                &json!({"messages": []}),
            )
            .unwrap();
        store
            .complete_llm_trace(
                trace2,
                &json!({"text": "done", "tool_calls": []}),
                Some(1),
                Some(1),
                Some(10),
                Some(5),
            )
            .unwrap();
        store
            .append_event(
                "ses_test",
                Some(2),
                EV_SESSION_COMPLETED,
                None,
                Some("completed"),
                &json!({}),
            )
            .unwrap();
        store
            .finalize_session("ses_test", "completed", Some("done"))
            .unwrap();
    }

    #[test]
    fn mock_replay_reconstructs_turns_and_verifies_hashes() {
        let store = S::open_in_memory().unwrap();
        seed(&store);
        let report = replay_mock(&store, "ses_test", true).unwrap();
        assert_eq!(report.turns.len(), 2);
        assert_eq!(report.turns[0].turn, 1);
        assert_eq!(report.turns[0].assistant_text, "let me look");
        assert_eq!(report.turns[0].tool_calls.len(), 1);
        assert_eq!(report.turns[0].tool_calls[0].tool_name, "read_file");
        assert!(report.hash_checks.iter().all(|h| h.matched));
        assert!(report.verified);
        assert_eq!(report.network_calls, 0);
        assert_eq!(report.repo_mutations, 0);
        // deterministic: re-running produces identical report
        let r2 = replay_mock(&store, "ses_test", true).unwrap();
        assert_eq!(
            serde_json::to_value(&report).unwrap(),
            serde_json::to_value(&r2).unwrap()
        );
    }

    #[test]
    fn tampered_output_fails_hash_verification_with_exit_6() {
        let store = S::open_in_memory().unwrap();
        seed(&store);
        // tamper with the stored tool output
        store
            .tool_call_completed(
                "ses_test",
                "tc1",
                &json!({"content": "tampered"}),
                &sha256_hex(b"hello"),
            )
            .unwrap();
        let err = replay_mock(&store, "ses_test", true).unwrap_err();
        assert_eq!(err.exit_code(), 6);
        // without --verify-hash the report is still produced and flags mismatch
        let report = replay_mock(&store, "ses_test", false).unwrap();
        assert!(!report.verified);
    }
}
