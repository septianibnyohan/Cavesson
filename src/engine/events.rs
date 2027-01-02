//! The event vocabulary every front-end renders ([`UiEvent`]) and the session
//! snapshots carried with it ([`EngineInfo`], [`HistoryItem`]). Serialised as
//! `{"type": "...", ...}` for the GUI, so the wire format lives in one file:
//! this module changes only when what a front-end can draw changes.

use crate::llm::Usage;
use serde::Serialize;

/// Everything a front-end needs to draw the conversation. Serialised as
/// `{"type": "...", ...}` for the GUI.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiEvent {
    /// Informational line (slash-command output, notices).
    Log {
        message: String,
    },
    /// Streaming assistant text.
    Delta {
        text: String,
    },
    /// The current assistant message is complete.
    EndText,
    Turn {
        turn: u32,
        max_turns: u32,
    },
    ToolStarted {
        name: String,
        summary: String,
    },
    ToolFinished {
        name: String,
        ok: bool,
        ms: u64,
        detail: String,
    },
    /// Low-level metrics (`llm.response`, ...). Safe to ignore.
    Metrics {
        kind: String,
        data: serde_json::Value,
    },
    /// The episode stopped with an error.
    Failed {
        code: i32,
        message: String,
    },
    Cancelled,
    /// Session / usage snapshot (sent after every command and episode).
    Session {
        info: EngineInfo,
    },
    EpisodeStarted {
        prompt: String,
    },
    EpisodeFinished {
        status: String,
        exit_code: i32,
        turns: u32,
        final_answer: Option<String>,
        usage: Usage,
    },
    /// A tool needs the user's approval; answer with `Engine::resolve_approval`.
    Approval {
        id: u64,
        tool: String,
        summary: String,
        mode: String,
        ambiguous: bool,
    },
    /// The user typed `/exit`.
    ExitRequested,
}

/// Snapshot of the active session.
#[derive(Debug, Clone, Serialize)]
pub struct EngineInfo {
    pub session_id: String,
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub repo_root: String,
    pub busy: bool,
    pub turns: u32,
    pub max_turns: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

/// One message of the stored conversation (used to redraw a resumed session).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryItem {
    /// `user` | `assistant` | `tool_call` | `tool`
    pub role: String,
    pub text: String,
}

/// Slash commands offered by completion menus (TUI and GUI). Re-exported here
/// next to the events they are announced with; the canonical copy lives in
/// [`super::commands`].
pub use super::commands::SLASH_COMMANDS;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_serialize_with_a_type_tag() {
        let v = serde_json::to_value(UiEvent::ToolFinished {
            name: "read_file".into(),
            ok: false,
            ms: 3,
            detail: "x".into(),
        })
        .unwrap();
        assert_eq!(v["type"], "tool_finished");
        assert_eq!(v["ok"], false);
        assert_eq!(
            serde_json::to_value(UiEvent::EndText).unwrap()["type"],
            "end_text"
        );
    }
}
