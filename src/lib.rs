//! Cavesson — library surface used by the `cavesson` binary and tests.
//!
//! Module map for the three interfaces: [`engine`] holds the one chat machine
//! they all run on (`ChatOptions`, slash commands, episodes, `Engine`), while
//! [`chat`] is only the terminal/CLI shell around it.

pub mod agent;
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
