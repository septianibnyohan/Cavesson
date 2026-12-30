//! The UI state machine: turns engine events and key presses into state and
//! [`Action`]s. It never touches the terminal, so it is unit-tested directly.

use crate::input::Input;
use cavesson::engine::{ApprovalChoice, EngineInfo, HistoryItem, UiEvent, SLASH_COMMANDS};
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ToolState {
    Running,
    Ok(u64),
    Failed(String),
}

#[derive(Debug, Clone)]
pub(crate) enum Item {
    User(String),
    Assistant(String),
    Tool {
        name: String,
        summary: String,
        state: ToolState,
    },
    Notice(String),
    Error(String),
}

#[derive(Debug, Clone)]
pub(crate) struct ApprovalPrompt {
    pub(crate) id: u64,
    pub(crate) tool: String,
    pub(crate) summary: String,
    pub(crate) mode: String,
    pub(crate) ambiguous: bool,
}

/// What the event loop must do after a key press.
#[derive(Debug, PartialEq)]
pub enum Action {
    None,
    Submit(String),
    Cancel,
    Resolve(u64, ApprovalChoice),
    Quit,
}

#[derive(Default)]
pub struct App {
    pub(crate) items: Vec<Item>,
    pub(crate) input: Input,
    /// Lines scrolled up from the bottom (0 = following the output).
    pub(crate) scroll: usize,
    pub(crate) info: Option<EngineInfo>,
    pub(crate) busy: bool,
    pub(crate) turn: Option<(u32, u32)>,
    pub(crate) approval: Option<ApprovalPrompt>,
    pub(crate) tick: u64,
    pub(crate) streaming: bool,
    pub(crate) streamed_in_episode: bool,
    pub(crate) sent: Vec<String>,
    pub(crate) sent_idx: Option<usize>,
    pub(crate) draft: String,
    pub(crate) quit_armed: bool,
}

impl App {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    pub(crate) fn spinner(&self) -> &'static str {
        const F: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        F[(self.tick as usize) % F.len()]
    }

    /// Replace the conversation with the stored history of a session.
    pub fn load_history(&mut self, history: Vec<HistoryItem>) {
        self.items.clear();
        self.streaming = false;
        for h in history {
            self.items.push(match h.role.as_str() {
                "user" => Item::User(h.text),
                "assistant" => Item::Assistant(h.text),
                "tool_call" => {
                    let (name, summary) = h
                        .text
                        .split_once("  ")
                        .map(|(a, b)| (a.to_string(), b.to_string()))
                        .unwrap_or((h.text.clone(), String::new()));
                    Item::Tool {
                        name,
                        summary,
                        state: ToolState::Ok(0),
                    }
                }
                _ => Item::Notice(h.text),
            });
        }
        self.scroll = 0;
    }

    /// Apply an engine event. Returns `true` when the active session changed
    /// (the caller then reloads the stored history).
    pub fn on_ui(&mut self, ev: UiEvent) -> bool {
        match ev {
            UiEvent::Log { message } => {
                self.streaming = false;
                self.items.push(Item::Notice(message));
            }
            UiEvent::Delta { text } => {
                self.streamed_in_episode = true;
                match (self.streaming, self.items.last_mut()) {
                    (true, Some(Item::Assistant(buf))) => buf.push_str(&text),
                    _ => {
                        self.items.push(Item::Assistant(text));
                        self.streaming = true;
                    }
                }
            }
            UiEvent::EndText => self.streaming = false,
            UiEvent::Turn { turn, max_turns } => self.turn = Some((turn, max_turns)),
            UiEvent::ToolStarted { name, summary } => {
                self.streaming = false;
                self.items.push(Item::Tool {
                    name,
                    summary,
                    state: ToolState::Running,
                });
            }
            UiEvent::ToolFinished {
                name,
                ok,
                ms,
                detail,
            } => {
                let hit = self.items.iter_mut().rev().find_map(|it| match it {
                    Item::Tool { name: n, state, .. }
                        if *n == name && *state == ToolState::Running =>
                    {
                        Some(state)
                    }
                    _ => None,
                });
                let new = if ok {
                    ToolState::Ok(ms)
                } else {
                    ToolState::Failed(detail)
                };
                if let Some(state) = hit {
                    *state = new;
                }
            }
            UiEvent::Metrics { .. } => {}
            UiEvent::Failed { code, message } => {
                self.streaming = false;
                self.items
                    .push(Item::Error(format!("stopped (exit {}): {}", code, message)));
            }
            UiEvent::Cancelled => {
                self.streaming = false;
                self.items.push(Item::Notice("■ turn cancelled".into()));
            }
            UiEvent::Session { info } => {
                let changed = self
                    .info
                    .as_ref()
                    .map(|p| p.session_id != info.session_id)
                    .unwrap_or(true);
                self.busy = info.busy;
                self.info = Some(info);
                return changed;
            }
            UiEvent::EpisodeStarted { .. } => {
                self.streamed_in_episode = false;
                self.streaming = false;
                self.busy = true;
            }
            UiEvent::EpisodeFinished {
                status,
                final_answer,
                ..
            } => {
                self.streaming = false;
                self.turn = None;
                self.busy = false;
                if let Some(a) = final_answer {
                    if !self.streamed_in_episode && !a.trim().is_empty() {
                        self.items.push(Item::Assistant(a));
                    }
                }
                if status == "completed" {
                    self.items.push(Item::Notice(String::new()));
                }
            }
            UiEvent::Approval {
                id,
                tool,
                summary,
                mode,
                ambiguous,
            } => {
                self.approval = Some(ApprovalPrompt {
                    id,
                    tool,
                    summary,
                    mode,
                    ambiguous,
                });
            }
            UiEvent::ExitRequested => {}
        }
        false
    }

    // ---- input -------------------------------------------------------------

    pub fn on_paste(&mut self, s: &str) {
        if self.approval.is_none() {
            self.input.insert_str(s);
        }
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        match m.kind {
            MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_add(3),
            MouseEventKind::ScrollDown => self.scroll = self.scroll.saturating_sub(3),
            _ => {}
        }
    }

    pub(crate) fn completions(&self) -> Vec<(&'static str, &'static str)> {
        let t = self.input.text();
        if !t.starts_with('/') || t.contains('\n') || t.contains(' ') {
            return Vec::new();
        }
        SLASH_COMMANDS
            .iter()
            .filter(|(c, _)| c.starts_with(t))
            .copied()
            .collect()
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // Approval dialog swallows everything else.
        if let Some(ap) = self.approval.clone() {
            let choice = match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => Some(ApprovalChoice::Approve),
                KeyCode::Char('a') | KeyCode::Char('A') => Some(ApprovalChoice::Always),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    Some(ApprovalChoice::Deny)
                }
                KeyCode::Char('c') if ctrl => Some(ApprovalChoice::Deny),
                _ => None,
            };
            if let Some(c) = choice {
                self.approval = None;
                let verb = match c {
                    ApprovalChoice::Approve => "approved",
                    ApprovalChoice::Always => "always allowed",
                    ApprovalChoice::Deny => "denied",
                };
                self.items
                    .push(Item::Notice(format!("{} `{}`", verb, ap.tool)));
                return Action::Resolve(ap.id, c);
            }
            return Action::None;
        }

        match key.code {
            KeyCode::Char('c') if ctrl => {
                if self.busy {
                    return Action::Cancel;
                }
                if !self.input.is_empty() {
                    self.input.take();
                    self.quit_armed = false;
                    return Action::None;
                }
                return Action::Quit;
            }
            KeyCode::Char('d') if ctrl => {
                if self.input.is_empty() {
                    return Action::Quit;
                }
                self.input.delete();
            }
            KeyCode::Esc => {
                if self.busy {
                    return Action::Cancel;
                }
                self.scroll = 0;
            }
            // newline
            KeyCode::Char('j') if ctrl => self.input.insert('\n'),
            KeyCode::Enter if shift || alt || ctrl => self.input.insert('\n'),
            KeyCode::Enter => {
                // `\` + Enter continues the message on a new line.
                if self.input.text().ends_with('\\') {
                    self.input.backspace();
                    self.input.insert('\n');
                    return Action::None;
                }
                let text = self.input.text().trim().to_string();
                if text.is_empty() {
                    return Action::None;
                }
                if self.busy {
                    self.items.push(Item::Notice(
                        "the agent is busy — press Esc to cancel it first".into(),
                    ));
                    return Action::None;
                }
                self.input.take();
                self.sent_idx = None;
                if self.sent.last() != Some(&text) {
                    self.sent.push(text.clone());
                }
                self.scroll = 0;
                self.items.push(Item::User(text.clone()));
                return Action::Submit(text);
            }
            KeyCode::Tab => {
                let c = self.completions();
                if let Some((cmd, _)) = c.first() {
                    self.input.set(cmd);
                }
            }
            // editing
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => self.input.right(),
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Char('e') if ctrl => self.input.end(),
            KeyCode::Char('w') if ctrl => self.input.delete_word_back(),
            KeyCode::Char('u') if ctrl => {
                self.input.take();
            }
            KeyCode::Up => {
                if !self.input.move_line(true) {
                    self.history_prev();
                }
            }
            KeyCode::Down => {
                if !self.input.move_line(false) {
                    self.history_next();
                }
            }
            KeyCode::PageUp => self.scroll = self.scroll.saturating_add(10),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(10),
            KeyCode::Char(c) if !ctrl && !alt => self.input.insert(c),
            _ => {}
        }
        Action::None
    }

    fn history_prev(&mut self) {
        if self.sent.is_empty() {
            return;
        }
        let idx = match self.sent_idx {
            None => {
                self.draft = self.input.text().to_string();
                self.sent.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.sent_idx = Some(idx);
        let t = self.sent[idx].clone();
        self.input.set(&t);
    }

    fn history_next(&mut self) {
        match self.sent_idx {
            None => {}
            Some(i) if i + 1 < self.sent.len() => {
                self.sent_idx = Some(i + 1);
                let t = self.sent[i + 1].clone();
                self.input.set(&t);
            }
            Some(_) => {
                self.sent_idx = None;
                let d = std::mem::take(&mut self.draft);
                self.input.set(&d);
            }
        }
    }
}
