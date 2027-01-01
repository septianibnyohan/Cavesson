//! Cavesson — library surface used by the `cavesson` binary and tests.
//!
//! Module map for the three interfaces: [`engine`] holds the one chat machine
//! they all run on (`ChatOptions`, slash commands, episodes, `Engine`), while
//! [`chat`] is only the terminal/CLI shell around it. The interactive line
//! REPL (rustyline editor, history, Ctrl+J/Ctrl+C handling) lives behind the
//! `interactive` feature (default on), so TUI/GUI consumers can build the lib
//! with `default-features = false` and never compile rustyline.

pub mod agent;
#[cfg(feature = "interactive")]
pub mod chat;
pub mod config;
pub mod engine;
pub mod error;
pub mod llm;
pub mod mcp;
pub mod md;
pub mod memory;
pub mod observe;
pub mod patch;
pub mod replay;
pub mod schema;
pub mod security;
pub mod store;
pub mod tools;
pub mod util;
