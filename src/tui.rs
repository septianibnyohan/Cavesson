//! Full-screen terminal UI (`cavesson tui`), built on [`crate::engine::Engine`].
//!
//! * `Enter` sends · `Ctrl+J` / `Alt+Enter` / `\`+`Enter` insert a newline
//! * `PgUp`/`PgDn`/mouse wheel scroll · `Esc` / `Ctrl+C` cancel the running turn
//! * `Ctrl+D` (or `Ctrl+C` while idle) quits · `Tab` completes `/commands`
//! * tool approvals pop up as a dialog: `y` once · `a` always · `n` deny
//!
//! [`App`] is a pure state machine (no terminal access) so it is unit-tested
//! with ratatui's `TestBackend`.

use crate::agent::EventSink;
use crate::chat::ChatOptions;
use crate::engine::{ApprovalChoice, Engine, EngineInfo, HistoryItem, UiEvent};
use crate::error::{HarnessError, Result};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use ratatui::Frame;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

const ACCENT: Color = Color::Rgb(242, 169, 59); // brand amber
const OK: Color = Color::Green;
const WARN: Color = Color::Yellow;
const BAD: Color = Color::Red;
const DIM: Color = Color::DarkGray;
const CODE: Color = Color::Rgb(180, 200, 140);

fn dim() -> Style {
    Style::new().fg(DIM)
}

pub use crate::engine::SLASH_COMMANDS;

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

/// Word-wrap `text` to `width` display columns (hard-breaks over-long words,
/// keeps indentation and blank lines).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for logical in text.split('\n') {
        if logical.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cw = 0usize;
        let mut first = true;
        for word in logical.split(' ') {
            let ww = UnicodeWidthStr::width(word);
            if first {
                first = false;
            } else if cw + 1 + ww <= width {
                cur.push(' ');
                cw += 1;
            } else {
                out.push(std::mem::take(&mut cur));
                cw = 0;
            }
            if ww > width {
                for ch in word.chars() {
                    let w = UnicodeWidthChar::width(ch).unwrap_or(0);
                    if cw + w > width && cw > 0 {
                        out.push(std::mem::take(&mut cur));
                        cw = 0;
                    }
                    cur.push(ch);
                    cw += w;
                }
            } else {
                cur.push_str(word);
                cw += ww;
            }
        }
        out.push(cur);
    }
    out
}

/// Cut `s` to at most `width` columns, adding `…` when shortened.
fn clip(s: &str, width: usize) -> String {
    if UnicodeWidthStr::width(s) <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for ch in s.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

/// Style `` `code` `` and `**bold**` inside one already-wrapped line. A marker
/// that is not paired on the line is printed literally.
fn inline_spans(line: &str, base: Style) -> Vec<Span<'static>> {
    let ticks = line.matches('`').count();
    let stars = line.matches("**").count();
    let code_ok = ticks >= 2 && ticks.is_multiple_of(2);
    let bold_ok = stars >= 2 && stars.is_multiple_of(2);
    if !code_ok && !bold_ok {
        return vec![Span::styled(line.to_string(), base)];
    }
    let mut spans = Vec::new();
    let mut buf = String::new();
    let (mut in_code, mut in_bold) = (false, false);
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    let flush = |buf: &mut String, spans: &mut Vec<Span<'static>>, code: bool, bold: bool| {
        if buf.is_empty() {
            return;
        }
        let mut st = base;
        if code {
            st = Style::new().fg(CODE);
        }
        if bold {
            st = st.add_modifier(Modifier::BOLD);
        }
        spans.push(Span::styled(std::mem::take(buf), st));
    };
    while i < chars.len() {
        if code_ok && chars[i] == '`' {
            flush(&mut buf, &mut spans, in_code, in_bold);
            in_code = !in_code;
            i += 1;
        } else if bold_ok && !in_code && chars[i] == '*' && chars.get(i + 1) == Some(&'*') {
            flush(&mut buf, &mut spans, in_code, in_bold);
            in_bold = !in_bold;
            i += 2;
        } else {
            buf.push(chars[i]);
            i += 1;
        }
    }
    flush(&mut buf, &mut spans, in_code, in_bold);
    spans
}

// ---------------------------------------------------------------------------
// Input box
// ---------------------------------------------------------------------------

/// Multi-line text input with a cursor measured in characters.
#[derive(Debug, Default, Clone)]
pub struct Input {
    text: String,
    cursor: usize,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    pub fn set(&mut self, s: &str) {
        self.text = s.to_string();
        self.cursor = self.text.chars().count();
    }
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }
    fn byte(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }
    fn len(&self) -> usize {
        self.text.chars().count()
    }
    pub fn insert(&mut self, c: char) {
        let b = self.byte(self.cursor);
        self.text.insert(b, c);
        self.cursor += 1;
    }
    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let b = self.byte(self.cursor);
        self.text.insert_str(b, &s);
        self.cursor += s.chars().count();
    }
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let b = self.byte(self.cursor - 1);
        self.text.remove(b);
        self.cursor -= 1;
    }
    pub fn delete(&mut self) {
        if self.cursor >= self.len() {
            return;
        }
        let b = self.byte(self.cursor);
        self.text.remove(b);
    }
    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }
    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }
    fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }
    /// Start index (in chars) of the line containing the cursor.
    fn line_start(&self) -> usize {
        let c = self.chars();
        let mut i = self.cursor;
        while i > 0 && c[i - 1] != '\n' {
            i -= 1;
        }
        i
    }
    fn line_end(&self) -> usize {
        let c = self.chars();
        let mut i = self.cursor;
        while i < c.len() && c[i] != '\n' {
            i += 1;
        }
        i
    }
    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }
    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }
    pub fn delete_word_back(&mut self) {
        let c = self.chars();
        let mut i = self.cursor;
        while i > 0 && c[i - 1].is_whitespace() && c[i - 1] != '\n' {
            i -= 1;
        }
        while i > 0 && !c[i - 1].is_whitespace() {
            i -= 1;
        }
        let (a, b) = (self.byte(i), self.byte(self.cursor));
        self.text.replace_range(a..b, "");
        self.cursor = i;
    }
    /// Zero-based line of the cursor and the number of lines.
    pub fn line_info(&self) -> (usize, usize) {
        let before: String = self.text.chars().take(self.cursor).collect();
        (
            before.matches('\n').count(),
            self.text.matches('\n').count() + 1,
        )
    }
    /// Move one line up/down keeping the column. Returns false at the edge.
    pub fn move_line(&mut self, up: bool) -> bool {
        let (line, total) = self.line_info();
        if (up && line == 0) || (!up && line + 1 >= total) {
            return false;
        }
        let col = self.cursor - self.line_start();
        let c = self.chars();
        if up {
            let prev_end = self.line_start() - 1; // the '\n' before this line
            let mut ps = prev_end;
            while ps > 0 && c[ps - 1] != '\n' {
                ps -= 1;
            }
            self.cursor = ps + col.min(prev_end - ps);
        } else {
            let ns = self.line_end() + 1;
            let mut ne = ns;
            while ne < c.len() && c[ne] != '\n' {
                ne += 1;
            }
            self.cursor = ns + col.min(ne - ns);
        }
        true
    }

    /// Hard-wrap into display rows; returns the rows and the cursor's
    /// (row, column) in that layout.
    fn layout(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(1);
        let mut rows = vec![String::new()];
        let (mut col, mut cur) = (0usize, (0usize, 0usize));
        for (i, ch) in self.text.chars().enumerate() {
            if i == self.cursor {
                cur = (rows.len() - 1, col);
            }
            if ch == '\n' {
                rows.push(String::new());
                col = 0;
                continue;
            }
            let w = UnicodeWidthChar::width(ch).unwrap_or(0);
            if col + w > width {
                rows.push(String::new());
                col = 0;
                if i == self.cursor {
                    cur = (rows.len() - 1, 0);
                }
            }
            rows.last_mut().unwrap().push(ch);
            col += w;
        }
        if self.cursor >= self.len() {
            if col >= width {
                rows.push(String::new());
                col = 0;
            }
            cur = (rows.len() - 1, col);
        }
        (rows, cur)
    }
}

// ---------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum ToolState {
    Running,
    Ok(u64),
    Failed(String),
}

#[derive(Debug, Clone)]
enum Item {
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
struct ApprovalPrompt {
    id: u64,
    tool: String,
    summary: String,
    mode: String,
    ambiguous: bool,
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
    items: Vec<Item>,
    input: Input,
    /// Lines scrolled up from the bottom (0 = following the output).
    scroll: usize,
    info: Option<EngineInfo>,
    busy: bool,
    turn: Option<(u32, u32)>,
    approval: Option<ApprovalPrompt>,
    tick: u64,
    streaming: bool,
    streamed_in_episode: bool,
    sent: Vec<String>,
    sent_idx: Option<usize>,
    draft: String,
    quit_armed: bool,
}

impl App {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    fn spinner(&self) -> &'static str {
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

    fn completions(&self) -> Vec<(&'static str, &'static str)> {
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

    // ---- rendering ---------------------------------------------------------

    /// Render the whole conversation to wrapped terminal lines.
    fn conversation(&self, width: usize) -> Vec<Line<'static>> {
        let w = width.saturating_sub(2).max(10);
        let mut out: Vec<Line<'static>> = Vec::new();
        for item in &self.items {
            match item {
                Item::User(t) => {
                    out.push(Line::default());
                    for (i, row) in wrap(t, w).into_iter().enumerate() {
                        let prefix = if i == 0 { "❯ " } else { "  " };
                        out.push(Line::from(vec![
                            Span::styled(
                                prefix,
                                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(row, Style::new().add_modifier(Modifier::BOLD)),
                        ]));
                    }
                }
                Item::Assistant(t) => {
                    out.push(Line::default());
                    let mut in_code = false;
                    for logical in t.split('\n') {
                        let trimmed = logical.trim_start();
                        if trimmed.starts_with("```") {
                            in_code = !in_code;
                            out.push(Line::from(Span::styled(
                                format!("  {}", clip(trimmed, w)),
                                dim(),
                            )));
                            continue;
                        }
                        if in_code {
                            for row in wrap(logical, w.saturating_sub(2)) {
                                out.push(Line::from(vec![
                                    Span::styled("│ ", dim()),
                                    Span::styled(row, Style::new().fg(CODE)),
                                ]));
                            }
                            continue;
                        }
                        let (text, style, indent) = if let Some(h) = trimmed.strip_prefix("### ") {
                            (h.to_string(), Style::new().add_modifier(Modifier::BOLD), 0)
                        } else if let Some(h) = trimmed
                            .strip_prefix("## ")
                            .or_else(|| trimmed.strip_prefix("# "))
                        {
                            (
                                h.to_string(),
                                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
                                0,
                            )
                        } else if let Some(b) = trimmed
                            .strip_prefix("- ")
                            .or_else(|| trimmed.strip_prefix("* "))
                        {
                            let lead = logical.len() - trimmed.len();
                            (format!("{}• {}", " ".repeat(lead), b), Style::new(), 2)
                        } else {
                            (logical.to_string(), Style::new(), 0)
                        };
                        for (i, row) in wrap(&text, w).into_iter().enumerate() {
                            let mut spans = vec![Span::raw("  ")];
                            if i > 0 && indent > 0 {
                                spans.push(Span::raw(" ".repeat(indent)));
                            }
                            spans.extend(inline_spans(&row, style));
                            out.push(Line::from(spans));
                        }
                    }
                }
                Item::Tool {
                    name,
                    summary,
                    state,
                } => {
                    out.push(Line::from(vec![
                        Span::styled("  ▸ ", Style::new().fg(WARN)),
                        Span::styled(clip(name, w), Style::new().add_modifier(Modifier::BOLD)),
                        Span::styled(
                            format!("  {}", clip(summary, w.saturating_sub(name.width() + 6))),
                            dim(),
                        ),
                    ]));
                    match state {
                        ToolState::Running => out.push(Line::from(Span::styled(
                            format!("    {} running", self.spinner()),
                            Style::new().fg(WARN),
                        ))),
                        ToolState::Ok(0) => {}
                        ToolState::Ok(ms) => out.push(Line::from(Span::styled(
                            format!("    ✓ ok · {} ms", ms),
                            Style::new().fg(OK),
                        ))),
                        ToolState::Failed(d) => {
                            for (i, row) in wrap(d, w.saturating_sub(4)).into_iter().enumerate() {
                                let p = if i == 0 { "    ✗ " } else { "      " };
                                out.push(Line::from(Span::styled(
                                    format!("{}{}", p, row),
                                    Style::new().fg(WARN),
                                )));
                            }
                        }
                    }
                }
                Item::Notice(t) => {
                    if t.is_empty() {
                        out.push(Line::default());
                        continue;
                    }
                    for row in wrap(t, w) {
                        out.push(Line::from(Span::styled(format!("  {}", row), dim())));
                    }
                }
                Item::Error(t) => {
                    out.push(Line::default());
                    for (i, row) in wrap(t, w.saturating_sub(2)).into_iter().enumerate() {
                        let p = if i == 0 { "✗ " } else { "  " };
                        out.push(Line::from(Span::styled(
                            format!("{}{}", p, row),
                            Style::new().fg(BAD).add_modifier(Modifier::BOLD),
                        )));
                    }
                }
            }
        }
        if self.busy && self.approval.is_none() {
            let label = match self.turn {
                Some((t, m)) => format!("  {} working · turn {}/{}", self.spinner(), t, m),
                None => format!("  {} working", self.spinner()),
            };
            out.push(Line::from(Span::styled(label, Style::new().fg(ACCENT))));
        }
        out
    }

    pub fn draw(&self, f: &mut Frame) {
        let area = f.area();
        let comps = self.completions();
        let hint_h = if comps.is_empty() { 0 } else { 1 };

        let inner_w = area.width.saturating_sub(4) as usize; // border + "❯ "
        let (rows, _) = self.input.layout(inner_w.max(1));
        let input_rows = rows.len().clamp(1, 6) as u16;

        let [header, body, hint, input, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(hint_h),
            Constraint::Length(input_rows + 2),
            Constraint::Length(1),
        ])
        .areas(area);

        self.draw_header(f, header);
        self.draw_body(f, body);
        if hint_h > 0 {
            let text: Vec<Span> = comps
                .iter()
                .take(6)
                .flat_map(|(c, d)| {
                    vec![
                        Span::styled(c.trim_end().to_string(), Style::new().fg(ACCENT)),
                        Span::styled(format!(" {}   ", d), dim()),
                    ]
                })
                .collect();
            f.render_widget(Paragraph::new(Line::from(text)), hint);
        }
        self.draw_input(f, input, inner_w.max(1));
        self.draw_footer(f, footer);
        if let Some(ap) = &self.approval {
            self.draw_approval(f, area, ap);
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let mut spans = vec![Span::styled(
            " cavesson ",
            Style::new()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        )];
        if let Some(i) = &self.info {
            let mode_color = match i.mode.as_str() {
                "yolo" => BAD,
                "trusted" => WARN,
                _ => OK,
            };
            spans.push(Span::styled(format!("  {}", i.session_id), dim()));
            spans.push(Span::styled("  ·  ", dim()));
            spans.push(Span::styled(i.mode.clone(), Style::new().fg(mode_color)));
            spans.push(Span::styled("  ·  ", dim()));
            spans.push(Span::raw(format!("{}:{}", i.provider, i.model)));
            spans.push(Span::styled("  ·  ", dim()));
            let repo = i.repo_root.rsplit('/').next().unwrap_or(&i.repo_root);
            spans.push(Span::styled(repo.to_string(), dim()));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn draw_body(&self, f: &mut Frame, area: Rect) {
        let width = area.width as usize;
        let h = area.height as usize;
        let mut lines = self.conversation(width);
        if lines.is_empty() {
            lines = welcome();
        }
        let total = lines.len();
        let max_scroll = total.saturating_sub(h);
        let scroll = self.scroll.min(max_scroll);
        let start = total.saturating_sub(h).saturating_sub(scroll);
        let visible: Vec<Line> = lines.into_iter().skip(start).take(h).collect();
        f.render_widget(Paragraph::new(visible), area);
        if scroll > 0 && area.height > 0 {
            let tag = format!(" ↓ {} more · PgDn ", scroll);
            let w = tag.width() as u16;
            if area.width > w {
                let r = Rect::new(area.x + area.width - w, area.y + area.height - 1, w, 1);
                f.render_widget(
                    Paragraph::new(Span::styled(tag, Style::new().fg(Color::Black).bg(ACCENT))),
                    r,
                );
            }
        }
    }

    fn draw_input(&self, f: &mut Frame, area: Rect, text_w: usize) {
        let title = if self.busy {
            Line::from(vec![
                Span::styled(
                    format!(" {} working ", self.spinner()),
                    Style::new().fg(ACCENT),
                ),
                Span::styled("· Esc cancels ", dim()),
            ])
        } else {
            Line::from(Span::styled(" message ", dim()))
        };
        let border = if self.busy {
            dim()
        } else {
            Style::new().fg(ACCENT)
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(border)
            .title(title);
        let inner = block.inner(area);
        f.render_widget(block, area);

        let (rows, (crow, ccol)) = self.input.layout(text_w);
        let visible = inner.height as usize;
        let first = (crow + 1).saturating_sub(visible);
        let lines: Vec<Line> = rows
            .iter()
            .enumerate()
            .skip(first)
            .take(visible)
            .map(|(i, r)| {
                let prefix = if i == 0 {
                    Span::styled("❯ ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
                } else {
                    Span::raw("  ")
                };
                Line::from(vec![prefix, Span::raw(r.clone())])
            })
            .collect();
        f.render_widget(Paragraph::new(lines), inner);
        if self.approval.is_none() && inner.width > 0 && inner.height > 0 {
            let x = (inner.x as usize + 2 + ccol).min((inner.x + inner.width - 1) as usize);
            let y = (inner.y as usize + crow.saturating_sub(first))
                .min((inner.y + inner.height - 1) as usize);
            f.set_cursor_position((x as u16, y as u16));
        }
    }

    fn draw_footer(&self, f: &mut Frame, area: Rect) {
        let usage = match &self.info {
            Some(i) => format!(
                " {} turn(s) · {} in / {} out · ${:.4}",
                i.turns, i.input_tokens, i.output_tokens, i.cost_usd
            ),
            None => String::new(),
        };
        let keys = "Enter send · Ctrl+J newline · PgUp/PgDn scroll · Ctrl+D quit ";
        let w = area.width as usize;
        let pad = w.saturating_sub(usage.width() + keys.width());
        let line = if pad > 0 {
            Line::from(vec![
                Span::styled(usage, Style::new().fg(Color::Gray)),
                Span::raw(" ".repeat(pad)),
                Span::styled(keys, dim()),
            ])
        } else {
            Line::from(Span::styled(clip(&usage, w), dim()))
        };
        f.render_widget(Paragraph::new(line), area);
    }

    fn draw_approval(&self, f: &mut Frame, area: Rect, ap: &ApprovalPrompt) {
        let w = area.width.saturating_sub(6).clamp(20, 90);
        let text_w = w.saturating_sub(4) as usize;
        let mut lines: Vec<Line> = vec![Line::from(vec![
            Span::styled("Approve ", Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(
                ap.tool.clone(),
                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("   mode: {}", ap.mode), dim()),
        ])];
        if ap.ambiguous {
            lines.push(Line::from(Span::styled(
                "⚠ interrupted before — it may already have run",
                Style::new().fg(WARN),
            )));
        }
        lines.push(Line::default());
        for row in wrap(&ap.summary, text_w).into_iter().take(8) {
            lines.push(Line::from(Span::styled(row, Style::new().fg(CODE))));
        }
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("[y]", Style::new().fg(OK).add_modifier(Modifier::BOLD)),
            Span::raw(" approve   "),
            Span::styled("[a]", Style::new().fg(WARN).add_modifier(Modifier::BOLD)),
            Span::raw(format!(" always allow `{}`   ", ap.tool)),
            Span::styled("[n]", Style::new().fg(BAD).add_modifier(Modifier::BOLD)),
            Span::raw(" deny"),
        ]));
        let h = (lines.len() as u16 + 2).min(area.height);
        let r = Rect::new(
            area.x + (area.width.saturating_sub(w)) / 2,
            area.y + (area.height.saturating_sub(h)) / 2,
            w.min(area.width),
            h,
        );
        f.render_widget(Clear, r);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(WARN))
            .title(" approval required ")
            .title_alignment(Alignment::Left);
        let inner = block.inner(r);
        f.render_widget(block, r);
        f.render_widget(Paragraph::new(lines), inner);
    }
}

fn welcome() -> Vec<Line<'static>> {
    vec![
        Line::default(),
        Line::from(Span::styled(
            "  Welcome to cavesson",
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            "  Type a request and press Enter. Commands start with `/` (Tab completes).",
            dim(),
        )),
        Line::from(Span::styled(
            "  Ctrl+J adds a new line · Esc cancels a running turn · /help lists everything.",
            dim(),
        )),
    ]
}

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------

enum Msg {
    Term(Event),
    Ui(UiEvent),
}

/// Restores the terminal on drop (also when the loop returns early).
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<(ratatui::DefaultTerminal, Self)> {
        let terminal = ratatui::try_init()?;
        let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = execute!(
                std::io::stdout(),
                DisableMouseCapture,
                DisableBracketedPaste
            );
            prev(info);
        }));
        Ok((terminal, TerminalGuard))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        );
        ratatui::restore();
    }
}

/// Run the full-screen UI until the user quits. Returns the process exit code.
pub async fn run(root: PathBuf, opts: ChatOptions) -> Result<i32> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(HarnessError::Usage(
            "`cavesson tui` needs an interactive terminal; use `cavesson chat` for pipes/scripts"
                .into(),
        ));
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
    let sink: EventSink = {
        let tx = tx.clone();
        Arc::new(move |ev| {
            let _ = tx.send(Msg::Ui(ev));
        })
    };
    // Config / provider errors are reported on the normal screen.
    let engine = Engine::start(root, opts, sink).await?;

    {
        let (mut terminal, _guard) = TerminalGuard::enter()?;
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (tx, stop) = (tx.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match event::poll(Duration::from_millis(100)) {
                        Ok(true) => match event::read() {
                            Ok(ev) => {
                                if tx.send(Msg::Term(ev)).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        },
                        Ok(false) => {}
                        Err(_) => break,
                    }
                }
            })
        };

        let mut app = App::new();
        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        let mut quit = false;
        while !quit {
            terminal.draw(|f| app.draw(f))?;
            let mut batch = Vec::new();
            tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => batch.push(m),
                    None => break,
                },
                _ = ticker.tick() => app.tick(),
            }
            while let Ok(m) = rx.try_recv() {
                batch.push(m);
            }
            for m in batch {
                match m {
                    Msg::Ui(ev) => {
                        if matches!(ev, UiEvent::ExitRequested) {
                            quit = true;
                        }
                        if app.on_ui(ev) {
                            app.load_history(engine.history());
                        }
                    }
                    Msg::Term(Event::Key(k)) => match app.on_key(k) {
                        Action::Submit(t) => engine.submit(t),
                        Action::Cancel => engine.cancel(),
                        Action::Resolve(id, c) => {
                            engine.resolve_approval(id, c);
                        }
                        Action::Quit => quit = true,
                        Action::None => {}
                    },
                    Msg::Term(Event::Paste(s)) => app.on_paste(&s),
                    Msg::Term(Event::Mouse(m)) => app.on_mouse(m),
                    Msg::Term(_) => {}
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        let _ = reader.join();
    } // terminal restored here
    let summary = engine.close().await;
    println!("{}", summary);
    Ok(crate::error::EXIT_OK)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }
    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }
    fn type_str(app: &mut App, s: &str) {
        for c in s.chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
    }
    fn info(sid: &str) -> EngineInfo {
        EngineInfo {
            session_id: sid.into(),
            mode: "yolo".into(),
            provider: "mock".into(),
            model: "mock-1".into(),
            repo_root: "/tmp/demo".into(),
            busy: false,
            turns: 1,
            max_turns: 8,
            input_tokens: 10,
            output_tokens: 5,
            cost_usd: 0.0,
        }
    }
    fn screen(app: &App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                (0..w)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn wrap_breaks_words_and_keeps_blank_lines() {
        assert_eq!(wrap("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap("a\n\nb", 10), vec!["a", "", "b"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap("  indented", 20), vec!["  indented"]);
        assert_eq!(wrap("日本語日本語", 6), vec!["日本語", "日本語"]);
    }

    #[test]
    fn input_edits_and_moves_between_lines() {
        let mut i = Input::default();
        i.insert_str("hello\nworld");
        assert_eq!(i.line_info(), (1, 2));
        assert!(i.move_line(true));
        assert_eq!(i.line_info().0, 0);
        assert!(!i.move_line(true), "already on the first line");
        i.end();
        i.insert('!');
        assert_eq!(i.text(), "hello!\nworld");
        i.delete_word_back();
        assert_eq!(i.text(), "\nworld");
        i.set("héllo");
        i.backspace();
        assert_eq!(i.text(), "héll");
    }

    #[test]
    fn enter_submits_and_ctrl_j_adds_a_newline() {
        let mut app = App::new();
        type_str(&mut app, "line1");
        app.on_key(ctrl('j'));
        type_str(&mut app, "line2");
        assert_eq!(app.input.text(), "line1\nline2");
        assert_eq!(
            app.on_key(key(KeyCode::Enter)),
            Action::Submit("line1\nline2".into())
        );
        assert!(app.input.is_empty());
        // backslash continues the line
        type_str(&mut app, "a\\");
        assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.input.text(), "a\n");
        // empty input never submits
        app.input.take();
        assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
    }

    #[test]
    fn busy_blocks_submit_and_esc_cancels() {
        let mut app = App::new();
        app.busy = true;
        type_str(&mut app, "hi");
        assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
        assert_eq!(app.on_key(key(KeyCode::Esc)), Action::Cancel);
        assert_eq!(app.on_key(ctrl('c')), Action::Cancel);
    }

    #[test]
    fn ctrl_c_clears_then_quits_and_ctrl_d_quits_on_empty() {
        let mut app = App::new();
        type_str(&mut app, "abc");
        assert_eq!(app.on_key(ctrl('c')), Action::None);
        assert!(app.input.is_empty());
        assert_eq!(app.on_key(ctrl('c')), Action::Quit);
        assert_eq!(app.on_key(ctrl('d')), Action::Quit);
    }

    #[test]
    fn approval_dialog_captures_keys() {
        let mut app = App::new();
        app.on_ui(UiEvent::Approval {
            id: 7,
            tool: "run_command".into(),
            summary: "run_command: `ls`".into(),
            mode: "safe".into(),
            ambiguous: false,
        });
        assert_eq!(app.on_key(key(KeyCode::Char('x'))), Action::None);
        assert!(app.input.is_empty(), "typing is ignored while asking");
        let s = screen(&app, 80, 20);
        assert!(s.contains("approval required"), "{}", s);
        assert!(s.contains("run_command"), "{}", s);
        assert_eq!(
            app.on_key(key(KeyCode::Char('a'))),
            Action::Resolve(7, ApprovalChoice::Always)
        );
        assert!(app.approval.is_none());
    }

    #[test]
    fn events_build_a_readable_conversation() {
        let mut app = App::new();
        assert!(app.on_ui(UiEvent::Session {
            info: info("ses_1")
        }));
        assert!(!app.on_ui(UiEvent::Session {
            info: info("ses_1")
        }));
        assert!(app.on_ui(UiEvent::Session {
            info: info("ses_2")
        }));
        app.on_ui(UiEvent::EpisodeStarted { prompt: "p".into() });
        app.on_ui(UiEvent::ToolStarted {
            name: "read_file".into(),
            summary: "src/lib.rs".into(),
        });
        app.on_ui(UiEvent::ToolFinished {
            name: "read_file".into(),
            ok: true,
            ms: 12,
            detail: String::new(),
        });
        app.on_ui(UiEvent::ToolStarted {
            name: "read_file".into(),
            summary: "../x".into(),
        });
        app.on_ui(UiEvent::ToolFinished {
            name: "read_file".into(),
            ok: false,
            ms: 1,
            detail: "path escapes repo_root".into(),
        });
        app.on_ui(UiEvent::Delta {
            text: "# Title\nSome **bold** and `code`.\n".into(),
        });
        app.on_ui(UiEvent::Delta {
            text: "- item\n```rust\nlet x = 1;\n```".into(),
        });
        app.on_ui(UiEvent::EndText);
        app.on_ui(UiEvent::EpisodeFinished {
            status: "completed".into(),
            exit_code: 0,
            turns: 2,
            final_answer: Some("Some **bold** and `code`.".into()),
            usage: Default::default(),
        });
        // streamed text must not be duplicated by the final answer
        let assistants = app
            .items
            .iter()
            .filter(|i| matches!(i, Item::Assistant(_)))
            .count();
        assert_eq!(assistants, 1);
        let s = screen(&app, 70, 24);
        for needle in [
            "ses_2",
            "yolo",
            "read_file",
            "✓ ok · 12 ms",
            "✗ path escapes repo_root",
            "Title",
            "• item",
            "let x = 1;",
            "message",
        ] {
            assert!(s.contains(needle), "missing {:?} in:\n{}", needle, s);
        }
        assert!(!s.contains("**"), "bold markers are consumed:\n{}", s);
    }

    #[test]
    fn final_answer_is_shown_when_nothing_streamed() {
        let mut app = App::new();
        app.on_ui(UiEvent::EpisodeStarted { prompt: "p".into() });
        app.on_ui(UiEvent::EpisodeFinished {
            status: "completed".into(),
            exit_code: 0,
            turns: 1,
            final_answer: Some("the answer".into()),
            usage: Default::default(),
        });
        assert!(screen(&app, 60, 12).contains("the answer"));
    }

    #[test]
    fn scrolling_keeps_a_bottom_anchor_and_shows_indicator() {
        let mut app = App::new();
        for i in 0..60 {
            app.on_ui(UiEvent::Log {
                message: format!("line number {}", i),
            });
        }
        let s = screen(&app, 60, 14);
        assert!(s.contains("line number 59"), "{}", s);
        app.on_key(key(KeyCode::PageUp));
        let s = screen(&app, 60, 14);
        assert!(!s.contains("line number 59"), "{}", s);
        assert!(s.contains("more"), "{}", s);
        app.on_key(key(KeyCode::PageDown));
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn slash_completion_hint_and_tab() {
        let mut app = App::new();
        type_str(&mut app, "/se");
        let s = screen(&app, 100, 12);
        assert!(s.contains("/session") && s.contains("/sessions"), "{}", s);
        app.on_key(key(KeyCode::Tab));
        assert_eq!(app.input.text(), "/session");
    }

    #[test]
    fn history_navigation_restores_draft() {
        let mut app = App::new();
        type_str(&mut app, "first");
        app.on_key(key(KeyCode::Enter));
        type_str(&mut app, "draft");
        app.on_key(key(KeyCode::Up));
        assert_eq!(app.input.text(), "first");
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.input.text(), "draft");
    }

    #[test]
    fn renders_in_tiny_and_wide_terminals_without_panicking() {
        let mut app = App::new();
        app.on_ui(UiEvent::Session {
            info: info("ses_x"),
        });
        type_str(
            &mut app,
            "some long input that wraps around the narrow terminal width",
        );
        app.on_ui(UiEvent::Delta {
            text: "word ".repeat(80),
        });
        for (w, h) in [(1, 1), (10, 4), (20, 6), (40, 10), (200, 60)] {
            let _ = screen(&app, w, h);
        }
    }

    #[test]
    fn history_loads_user_assistant_and_tools() {
        let mut app = App::new();
        app.load_history(vec![
            HistoryItem {
                role: "user".into(),
                text: "hello".into(),
            },
            HistoryItem {
                role: "tool_call".into(),
                text: "read_file  a.txt".into(),
            },
            HistoryItem {
                role: "assistant".into(),
                text: "hi there".into(),
            },
        ]);
        let s = screen(&app, 60, 14);
        assert!(
            s.contains("❯ hello") && s.contains("read_file") && s.contains("hi there"),
            "{}",
            s
        );
    }
}
