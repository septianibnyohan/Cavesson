//! Cavesson — library surface used by the `cavesson` binary and tests.

pub mod agent;
pub mod chat;
pub mod config;
pub mod engine;
pub mod error;
pub mod llm;
pub mod mcp;
pub mod memory;
pub mod observe;
pub mod patch;
pub mod replay;
pub mod schema;
pub mod security;
pub mod store;
pub mod tools;
#[cfg(feature = "tui")]
pub mod tui;
pub mod util;
