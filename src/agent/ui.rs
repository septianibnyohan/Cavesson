//! UI sink layer: structured [`UiEvent`s], JSON lines and markdown rendering.

use crate::engine::UiEvent;
use serde_json::{json, Value};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// UI sink
// ---------------------------------------------------------------------------

/// Receiver of structured UI events (used by the TUI and the desktop GUI).
pub type EventSink = Arc<dyn Fn(UiEvent) + Send + Sync>;

#[derive(Clone)]
pub struct Ui {
    pub json: bool,
    pub silent: bool,
    /// Use ANSI colors (stdout is a terminal and `NO_COLOR` is not set).
    pub color: bool,
    /// When set, nothing is printed: every message becomes a [`UiEvent`].
    pub sink: Option<EventSink>,
    /// Line-buffered markdown renderer for streamed assistant text.
    md: Arc<std::sync::Mutex<crate::md::MdStream>>,
}

impl Ui {
    pub fn terminal(json: bool) -> Self {
        use std::io::IsTerminal;
        let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Self {
            json,
            silent: false,
            color,
            sink: None,
            md: Arc::new(std::sync::Mutex::new(crate::md::MdStream::new(color))),
        }
    }
    pub fn silent() -> Self {
        Self {
            json: false,
            silent: true,
            color: false,
            sink: None,
            md: Arc::new(std::sync::Mutex::new(crate::md::MdStream::new(false))),
        }
    }
    /// A UI that forwards structured events instead of printing (TUI / GUI).
    pub fn with_sink(sink: EventSink) -> Self {
        Self {
            json: false,
            silent: false,
            color: false,
            sink: Some(sink),
            md: Arc::new(std::sync::Mutex::new(crate::md::MdStream::new(false))),
        }
    }

    /// Wrap `text` in an ANSI style (e.g. "32" green, "2" dim) when colors are on.
    pub fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{}m{}\x1b[0m", code, text)
        } else {
            text.to_string()
        }
    }

    /// Send a structured event to the sink (no-op for plain terminal / JSON).
    pub fn emit(&self, ev: UiEvent) {
        if self.silent {
            return;
        }
        if let Some(sink) = &self.sink {
            sink(ev);
        }
    }

    /// Print a progress message. JSON mode receives `plain` (stable, machine
    /// readable); a terminal receives the friendlier `pretty` text. An empty
    /// `pretty` hides the message from humans (terminal and sink alike).
    pub fn pretty(&self, plain: &str, pretty: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            if !pretty.is_empty() {
                self.emit(UiEvent::Log {
                    message: plain.to_string(),
                });
            }
        } else if self.json {
            println!("{}", json!({"event": "log", "message": plain}));
        } else if !pretty.is_empty() {
            println!("{}", pretty);
        }
    }

    /// Like [`Ui::pretty`], but front-ends with a sink get the structured `ev`.
    pub fn step(&self, ev: UiEvent, plain: &str, pretty: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(ev);
        } else {
            self.pretty(plain, pretty);
        }
    }

    pub fn text_delta(&self, s: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::Delta {
                text: s.to_string(),
            });
        } else if self.json {
            println!("{}", json!({"event": "assistant.delta", "text": s}));
        } else {
            use std::io::Write;
            let out = if self.color {
                let mut md = self.md.lock().unwrap_or_else(|e| e.into_inner());
                md.push(s)
            } else {
                s.to_string()
            };
            if !out.is_empty() {
                print!("{}", out);
                let _ = std::io::stdout().flush();
            }
        }
    }
    pub fn end_text(&self) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::EndText);
        } else if !self.json {
            use std::io::Write;
            let out = if self.color {
                let mut md = self.md.lock().unwrap_or_else(|e| e.into_inner());
                md.finish()
            } else {
                String::new()
            };
            if out.is_empty() {
                println!();
            } else {
                print!("{}", out);
                if !out.ends_with('\n') {
                    println!();
                }
            }
            let _ = std::io::stdout().flush();
        }
    }
    pub fn line(&self, msg: &str) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::Log {
                message: msg.to_string(),
            });
        } else if self.json {
            println!("{}", json!({"event": "log", "message": msg}));
        } else {
            println!("{}", msg);
        }
    }
    pub fn event(&self, kind: &str, data: Value) {
        if self.silent {
            return;
        }
        if self.sink.is_some() {
            self.emit(UiEvent::Metrics {
                kind: kind.to_string(),
                data,
            });
        } else if self.json {
            println!("{}", json!({"event": kind, "data": data}));
        }
    }
}
