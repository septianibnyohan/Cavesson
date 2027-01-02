//! Small shared helpers for the agent loop.

use crate::llm::{ChatMessage, Role};
use crate::tools::describe_patch_targets;
use serde_json::Value;

pub(crate) enum ToolPhaseOutcome {
    Continue,
    Cancelled,
    Failed { message: String, code: i32 },
}

/// Insert a tool result message right after the assistant message that
/// requested the tool call (and after any sibling results), preserving
/// conversation order.
pub(crate) fn insert_tool_result(
    messages: &mut Vec<ChatMessage>,
    tool_call_id: &str,
    content: String,
) {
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
pub(crate) fn first_user_prompt(messages: &[ChatMessage]) -> String {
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

pub(crate) fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(n).collect();
        out.push('…');
        out
    }
}
