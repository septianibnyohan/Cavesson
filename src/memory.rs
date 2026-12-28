//! Memory strategy & isolation (PRD §9): per-session working context with
//! token-budget compaction, and repo-scoped episodic memory with TTL.

use crate::error::Result;
use crate::llm::{ChatMessage, ToolCall};
use crate::store::Store;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct FileSnippet {
    pub path: String,
    pub content: String,
}

/// Active turn history for a single session.
pub struct WorkingContext {
    pub max_tokens: usize,
    pub compaction_threshold: f64,
    pub system_prompt: String,
    pub messages: Vec<ChatMessage>,
    pub recent_diff: Option<String>,
    pub active_files: Vec<FileSnippet>,
    pub compactions: u32,
}

impl WorkingContext {
    pub fn new(system_prompt: String, max_tokens: usize, compaction_threshold: f64) -> Self {
        Self {
            max_tokens,
            compaction_threshold,
            system_prompt,
            messages: Vec::new(),
            recent_diff: None,
            active_files: Vec::new(),
            compactions: 0,
        }
    }

    /// Rough token estimate: ~4 chars per token.
    ///
    /// The system prompt is counted once: from the leading `system` message
    /// when the history carries one, otherwise from `self.system_prompt`.
    pub fn estimate_tokens(&self) -> usize {
        let has_system_msg = self
            .messages
            .iter()
            .take_while(|m| m.role == crate::llm::Role::System)
            .count()
            > 0;
        let mut total = if has_system_msg {
            0
        } else {
            self.system_prompt.len() / 4
        };
        for m in &self.messages {
            total += message_tokens(m);
        }
        total += self.recent_diff.as_ref().map(|d| d.len() / 4).unwrap_or(0);
        total
    }

    pub fn should_compact(&self) -> bool {
        let est = self.estimate_tokens();
        est as f64 >= (self.max_tokens as f64) * self.compaction_threshold
    }

    pub fn push(&mut self, msg: ChatMessage) {
        self.messages.push(msg);
    }

    /// Compact the context by replacing older turns with a deterministic summary.
    ///
    /// The kept tail is budget-aware: it keeps the most recent messages that fit
    /// in half of the compaction target instead of a fixed message count, so a
    /// single large tool result cannot make the "compacted" context exceed the
    /// budget again (which previously caused compaction on every turn).
    ///
    /// Oversized tool outputs surviving in the tail are truncated head/tail so
    /// the resulting history lands under the threshold.
    ///
    /// Invariants preserved (required by OpenAI/DeepSeek-compatible APIs):
    /// * leading `system` messages are never compacted away;
    /// * an assistant message with `tool_calls` is never separated from its
    ///   `tool` result messages — the cut point always moves back to the
    ///   assistant message that owns the tool results;
    /// * the resulting history passes [`fix_tool_pairing`].
    pub fn compact(&mut self) -> bool {
        use crate::llm::Role;
        let sys_count = self
            .messages
            .iter()
            .take_while(|m| m.role == Role::System)
            .count();
        let conv_len = self.messages.len().saturating_sub(sys_count);
        if conv_len <= 2 {
            return false;
        }

        let threshold_tokens = (self.max_tokens as f64 * self.compaction_threshold).max(1.0);
        // Keep the newest messages that fit in half of the compaction target.
        let tail_budget = ((threshold_tokens * 0.5).floor() as usize).max(16);

        let mut tail_start = self.messages.len();
        let mut acc = 0usize;
        while tail_start > sys_count {
            let t = message_tokens(&self.messages[tail_start - 1]);
            if tail_start < self.messages.len() && acc + t > tail_budget {
                break;
            }
            acc += t;
            tail_start -= 1;
        }
        // Never start the kept tail with a `tool` message: it must stay next to
        // the assistant message that requested the tool call.
        let mut cut = tail_start;
        while cut > sys_count && self.messages[cut].role == Role::Tool {
            cut -= 1;
        }

        let mut changed = false;
        let mut base: Vec<ChatMessage> = self.messages[..sys_count].to_vec();

        if cut > sys_count {
            // Preserve the original task statement verbatim when it is the
            // first conversation message; it is the one thing the model must
            // never lose after a compaction. A previous compaction summary is
            // not a task statement: it gets folded into the new summary.
            let first_is_task = self.messages[sys_count].role == Role::User
                && !is_summary_message(&self.messages[sys_count]);
            let task_msg = if cut > sys_count + 1 && first_is_task {
                base.push(self.messages[sys_count].clone());
                true
            } else {
                false
            };
            let summarize_from = if task_msg { sys_count + 1 } else { sys_count };
            let summary = build_summary(&self.messages[summarize_from..cut]);
            base.push(ChatMessage::user(summary));
            base.extend_from_slice(&self.messages[cut..]);
            self.messages = fix_tool_pairing(base);
            changed = true;
        }

        // Cap oversized tool outputs in the surviving history (head/tail keep),
        // tightening the cap until the compacted context is actually under the
        // threshold again — otherwise compaction would re-trigger every turn.
        let target_tokens = threshold_tokens.floor() as usize;
        let mut cap_tokens = (target_tokens / 2).max(64);
        if shrink_oversized_tool_results(&mut self.messages, cap_tokens) {
            changed = true;
        }
        while self.estimate_tokens() > target_tokens && cap_tokens > 32 {
            let next = (cap_tokens / 2).max(32);
            if next == cap_tokens {
                break;
            }
            cap_tokens = next;
            if shrink_oversized_tool_results(&mut self.messages, cap_tokens) {
                changed = true;
            } else {
                break;
            }
        }

        if changed {
            self.compactions += 1;
        }
        changed
    }

    pub fn snapshot(&self) -> Value {
        json!({
            "messages": self.messages.len(),
            "estimated_tokens": self.estimate_tokens(),
            "max_tokens": self.max_tokens,
            "compactions": self.compactions,
            "recent_diff": self.recent_diff,
            "active_files": self.active_files.iter().map(|f| &f.path).collect::<Vec<_>>(),
        })
    }
}

/// Rough token count of a single chat message.
pub fn message_tokens(m: &ChatMessage) -> usize {
    let mut total = m.content.as_ref().map(|c| c.len() / 4).unwrap_or(0) + 4;
    for tc in &m.tool_calls {
        total += (tc.name.len() + tc.arguments.len()) / 4 + 4;
    }
    if let Some(id) = &m.tool_call_id {
        total += id.len() / 4 + 2;
    }
    total
}

/// Collapse whitespace and truncate to at most `max_chars` characters.
fn squeeze(input: &str, max_chars: usize) -> String {
    let collapsed: String = input.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// Header of the synthetic user message produced by [`WorkingContext::compact`].
pub const SUMMARY_HEADER: &str = "Conversation summary (older turns compacted):";

fn is_summary_message(m: &ChatMessage) -> bool {
    m.content
        .as_deref()
        .map(|c| c.starts_with(SUMMARY_HEADER))
        .unwrap_or(false)
}

/// Build a bounded, tool-aware summary of the messages being compacted away.
///
/// Includes a digest of every tool call (`name(args)`) and its result size and
/// preview, so the model does not forget what it already inspected and stops
/// re-reading the same files.
fn build_summary(messages: &[ChatMessage]) -> String {
    use crate::llm::Role;
    use std::collections::HashMap;
    const MAX_SUMMARY_CHARS: usize = 1600;

    let mut lines: Vec<String> = vec![SUMMARY_HEADER.to_string()];
    let mut calls: HashMap<String, (String, String)> = HashMap::new();
    let mut omitted = 0usize;
    let mut used = lines[0].chars().count();

    let push_line =
        |lines: &mut Vec<String>, used: &mut usize, omitted: &mut usize, line: String| {
            let len = line.chars().count() + 1;
            if *used + len > MAX_SUMMARY_CHARS {
                *omitted += 1;
            } else {
                *used += len;
                lines.push(line);
            }
        };

    for m in messages {
        match m.role {
            Role::User => {
                if let Some(c) = &m.content {
                    if is_summary_message(m) {
                        // Carry forward digest lines from an earlier summary so
                        // repeated compactions do not lose what was already seen.
                        for line in c.lines().skip(1) {
                            let line = line.trim();
                            if !line.is_empty() {
                                push_line(&mut lines, &mut used, &mut omitted, squeeze(line, 200));
                            }
                        }
                    } else {
                        let c = squeeze(c, 160);
                        if !c.is_empty() {
                            push_line(
                                &mut lines,
                                &mut used,
                                &mut omitted,
                                format!("- user: {}", c),
                            );
                        }
                    }
                }
            }
            Role::Assistant => {
                if let Some(c) = &m.content {
                    let c = squeeze(c, 160);
                    if !c.is_empty() {
                        push_line(
                            &mut lines,
                            &mut used,
                            &mut omitted,
                            format!("- assistant: {}", c),
                        );
                    }
                }
                for tc in &m.tool_calls {
                    let args = squeeze(&tc.arguments, 80);
                    calls.insert(tc.id.clone(), (tc.name.clone(), args.clone()));
                    push_line(
                        &mut lines,
                        &mut used,
                        &mut omitted,
                        format!("- call {}({})", tc.name, args),
                    );
                }
            }
            Role::Tool => {
                let content = m.content.as_deref().unwrap_or("");
                let chars = content.chars().count();
                let preview = squeeze(content, 100);
                let desc = match m.tool_call_id.as_deref().and_then(|id| calls.get(id)) {
                    Some((name, args)) => format!("{}({})", name, args),
                    None => "tool".to_string(),
                };
                push_line(
                    &mut lines,
                    &mut used,
                    &mut omitted,
                    format!("- result {} -> {} chars: {}", desc, chars, preview),
                );
            }
            Role::System => {}
        }
    }
    if omitted > 0 {
        lines.push(format!("- ({} earlier lines omitted)", omitted));
    }
    lines.join("\n")
}

/// Truncate tool results whose estimated token count exceeds `cap_tokens`
/// (head/tail preserved) so the working context stays within budget.
fn shrink_oversized_tool_results(messages: &mut [ChatMessage], cap_tokens: usize) -> bool {
    use crate::llm::Role;
    let cap_chars = cap_tokens.max(32) * 4;
    let mut changed = false;
    for m in messages.iter_mut() {
        if m.role != Role::Tool {
            continue;
        }
        let Some(content) = m.content.as_deref() else {
            continue;
        };
        if content.len() <= cap_chars {
            continue;
        }
        let (short, truncated) = crate::util::truncate_head_tail(content, cap_chars);
        if truncated {
            let marker = format!(
                "[tool output truncated by context compaction: {} of {} chars omitted]\n",
                content.len().saturating_sub(short.len()),
                content.len()
            );
            let budget = cap_chars.saturating_sub(marker.len()).max(64);
            let (short, _) = crate::util::truncate_head_tail(content, budget);
            m.content = Some(format!("{}{}", marker, short));
            changed = true;
        }
    }
    changed
}

/// Repair the assistant(`tool_calls`) ↔ `tool` result pairing of a message list.
///
/// * `tool` messages that do not answer a preceding assistant `tool_calls`
///   message are dropped (providers reject orphan tool messages with HTTP 400);
/// * `tool_calls` that have no matching `tool` result are removed from the
///   assistant message;
/// * assistant messages that end up with neither text nor tool calls are dropped.
///
/// Valid histories pass through unchanged, so this is safe to run before every
/// provider request.
pub fn fix_tool_pairing(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    use crate::llm::Role;
    use std::collections::HashSet;

    let mut out: Vec<ChatMessage> = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        let m = &messages[i];
        match m.role {
            Role::Assistant if !m.tool_calls.is_empty() => {
                // Gather the contiguous tool results directly following this message.
                let mut j = i + 1;
                let mut results: Vec<&ChatMessage> = Vec::new();
                while j < messages.len() && messages[j].role == Role::Tool {
                    results.push(&messages[j]);
                    j += 1;
                }
                let valid_ids: HashSet<&str> =
                    m.tool_calls.iter().map(|tc| tc.id.as_str()).collect();
                let answered: HashSet<&str> = results
                    .iter()
                    .filter_map(|r| r.tool_call_id.as_deref())
                    .filter(|id| valid_ids.contains(id))
                    .collect();
                let kept_calls: Vec<ToolCall> = m
                    .tool_calls
                    .iter()
                    .filter(|tc| answered.contains(tc.id.as_str()))
                    .cloned()
                    .collect();
                let has_text = m
                    .content
                    .as_ref()
                    .map(|c| !c.trim().is_empty())
                    .unwrap_or(false);
                if !kept_calls.is_empty() || has_text {
                    out.push(ChatMessage {
                        role: Role::Assistant,
                        content: m.content.clone(),
                        tool_calls: kept_calls,
                        tool_call_id: None,
                    });
                }
                for r in results {
                    if let Some(id) = r.tool_call_id.as_deref() {
                        if answered.contains(id) {
                            out.push((*r).clone());
                        }
                    }
                }
                i = j;
            }
            Role::Tool => {
                // Orphan tool result without a preceding assistant tool_calls: drop it.
                i += 1;
            }
            _ => {
                out.push(m.clone());
                i += 1;
            }
        }
    }
    out
}

/// Repository-scoped episodic memory (isolated by `repo_hash`, TTL enforced in SQL).
pub struct MemoryManager {
    store: std::sync::Arc<Store>,
    repo_hash: String,
    ttl_days: u64,
    max_entries: usize,
}

impl MemoryManager {
    pub fn new(
        store: std::sync::Arc<Store>,
        repo_hash: String,
        ttl_days: u64,
        max_entries: usize,
    ) -> Self {
        Self {
            store,
            repo_hash,
            ttl_days,
            max_entries,
        }
    }

    pub fn repo_hash(&self) -> &str {
        &self.repo_hash
    }

    /// Record a decision or resolved error into episodic memory.
    pub fn remember(&self, kind: &str, summary: &str, content: &Value) -> Result<i64> {
        // Opportunistic cleanup so expired entries never accumulate.
        let _ = self.store.prune_expired_memory();
        self.store
            .add_episodic(&self.repo_hash, kind, summary, content, self.ttl_days)
    }

    pub fn recall(&self, query: &str, limit: usize) -> Result<Vec<crate::store::EpisodicEntry>> {
        let _ = self.store.prune_expired_memory();
        self.store.search_episodic(&self.repo_hash, query, limit)
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<crate::store::EpisodicEntry>> {
        let _ = self.store.prune_expired_memory();
        self.store
            .list_episodic(&self.repo_hash, limit.min(self.max_entries))
    }

    /// Render recalled memory as a prompt fragment.
    pub fn render_for_prompt(&self, query: &str, limit: usize) -> String {
        let entries = self.recall(query, limit).unwrap_or_default();
        if entries.is_empty() {
            return String::new();
        }
        let mut out = String::from("Relevant episodic memory for this repository:\n");
        for e in entries {
            out.push_str(&format!("- [{}] {}\n", e.kind, e.summary));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Role;

    #[test]
    fn compaction_reduces_message_count_and_keeps_tail() {
        let mut ctx = WorkingContext::new("sys".into(), 100, 0.8);
        ctx.push(ChatMessage::user("original task"));
        for i in 0..10 {
            ctx.push(ChatMessage::user(format!("turn {}", i)));
            ctx.push(ChatMessage::assistant(
                Some(format!("answer {}", i)),
                vec![],
            ));
        }
        assert!(ctx.should_compact());
        let before = ctx.messages.len();
        assert!(ctx.compact());
        assert!(ctx.messages.len() < before);
        assert_eq!(ctx.compactions, 1);
        // last message preserved
        assert_eq!(
            ctx.messages.last().unwrap().content.as_deref(),
            Some("answer 9")
        );
        assert_eq!(ctx.messages[0].role, Role::User);
    }

    fn tool_msg(id: &str) -> ChatMessage {
        ChatMessage::tool_result(id, "ok")
    }

    /// Assert the provider-facing invariant: every `tool` message directly
    /// follows an assistant message whose `tool_calls` contains its id.
    fn assert_tool_pairing(messages: &[ChatMessage]) {
        let mut i = 0;
        while i < messages.len() {
            let m = &messages[i];
            if m.role == Role::Tool {
                panic!(
                    "orphan tool message at index {} (id={:?})",
                    i, m.tool_call_id
                );
            }
            if m.role == Role::Assistant && !m.tool_calls.is_empty() {
                let ids: Vec<&str> = m.tool_calls.iter().map(|t| t.id.as_str()).collect();
                let mut j = i + 1;
                while j < messages.len() && messages[j].role == Role::Tool {
                    let rid = messages[j].tool_call_id.as_deref().unwrap_or("");
                    assert!(
                        ids.contains(&rid),
                        "tool result {} has no matching tool_call",
                        rid
                    );
                    j += 1;
                }
                i = j;
                continue;
            }
            i += 1;
        }
    }

    #[test]
    fn compact_keeps_system_prompt_and_never_separates_tool_results() {
        let mut ctx = WorkingContext::new("sys".into(), 100, 0.8);
        ctx.messages.push(ChatMessage::system("SYSTEM PROMPT"));
        ctx.messages.push(ChatMessage::user("fix the build"));
        // one assistant turn with 4 parallel tool calls (the shape that broke DeepSeek)
        let calls: Vec<ToolCall> = (0..4)
            .map(|i| ToolCall {
                id: format!("call_{}", i),
                name: "read_file".into(),
                arguments: "{}".into(),
            })
            .collect();
        ctx.messages
            .push(ChatMessage::assistant(Some("reading files".into()), calls));
        for i in 0..4 {
            ctx.messages.push(tool_msg(&format!("call_{}", i)));
        }
        assert!(ctx.compact());
        assert_eq!(ctx.messages[0].role, Role::System);
        assert_eq!(ctx.messages[0].content.as_deref(), Some("SYSTEM PROMPT"));
        assert_tool_pairing(&ctx.messages);
        // the assistant message owning the tool results is retained with them
        assert!(ctx
            .messages
            .iter()
            .any(|m| m.role == Role::Assistant && m.tool_calls.len() == 4));
        assert_eq!(
            ctx.messages.iter().filter(|m| m.role == Role::Tool).count(),
            4
        );
    }

    #[test]
    fn compact_is_a_noop_when_tail_is_all_tool_results() {
        let mut ctx = WorkingContext::new("sys".into(), 100, 0.8);
        ctx.messages.push(ChatMessage::user("task"));
        ctx.messages
            .push(ChatMessage::assistant(Some("x".into()), vec![]));
        // 4 messages total after the original user message; tail of 4 starts at the user msg
        ctx.messages.push(ChatMessage::user("u2"));
        ctx.messages
            .push(ChatMessage::assistant(Some("a2".into()), vec![]));
        // no compaction possible when conversation length <= keep tail
        assert!(!ctx.compact());
    }

    #[test]
    fn fix_tool_pairing_repairs_the_deepseek_400_history() {
        // Shape captured from the failing session after the old compaction bug:
        // [user(summary), tool(orphan), assistant(tool_calls), tool, tool]
        let a_id = "call_00_ZvDAInBqvM9jdSvNe1kE2684";
        let b_id = "call_01_GAnT4eMiZ9NjUAXOHaG25247";
        let history = vec![
            ChatMessage::user("Conversation summary ..."),
            tool_msg("call_03_GiwshP4OGpcijUuqp7Mk9042"), // orphan
            ChatMessage::assistant(
                Some("Running build and reading files".into()),
                vec![
                    ToolCall {
                        id: a_id.into(),
                        name: "run_command".into(),
                        arguments: "{}".into(),
                    },
                    ToolCall {
                        id: "call_missing".into(),
                        name: "read_file".into(),
                        arguments: "{}".into(),
                    },
                ],
            ),
            tool_msg(a_id),
            tool_msg(b_id), // orphan: not part of the assistant's tool_calls
        ];
        let fixed = fix_tool_pairing(history);
        assert_tool_pairing(&fixed);
        // orphan tool messages dropped
        assert_eq!(fixed.iter().filter(|m| m.role == Role::Tool).count(), 1);
        // unpaired tool_call removed, paired one kept
        let assistant = fixed.iter().find(|m| m.role == Role::Assistant).unwrap();
        assert_eq!(assistant.tool_calls.len(), 1);
        assert_eq!(assistant.tool_calls[0].id, a_id);
        assert_eq!(fixed[0].role, Role::User);
    }

    #[test]
    fn fix_tool_pairing_is_identity_for_valid_history() {
        let valid = vec![
            ChatMessage::system("s"),
            ChatMessage::user("u"),
            ChatMessage::assistant(Some("a".into()), vec![]),
            ChatMessage::user("u2"),
            ChatMessage::assistant(
                None,
                vec![ToolCall {
                    id: "c1".into(),
                    name: "t".into(),
                    arguments: "{}".into(),
                }],
            ),
            tool_msg("c1"),
        ];
        let fixed = fix_tool_pairing(valid.clone());
        assert_eq!(fixed.len(), valid.len());
        assert_tool_pairing(&fixed);
    }

    #[test]
    fn episodic_memory_is_isolated_per_repo() {
        let store = std::sync::Arc::new(Store::open_in_memory().unwrap());
        let a = MemoryManager::new(store.clone(), "repo_a".into(), 30, 100);
        let b = MemoryManager::new(store.clone(), "repo_b".into(), 30, 100);
        a.remember("decision", "use saturating_sub for discounts", &json!({}))
            .unwrap();
        assert_eq!(a.recall("discount", 10).unwrap().len(), 1);
        assert_eq!(b.recall("discount", 10).unwrap().len(), 0);
    }
}
