//! Formal state machine (PRD §7): states and legal transitions.

use crate::error::{HarnessError, Result};
use serde::{Deserialize, Serialize};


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
}
