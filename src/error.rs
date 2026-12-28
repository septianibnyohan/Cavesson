//! Error types and the CLI exit-code contract (PRD §3.4).

use thiserror::Error;

pub const EXIT_OK: i32 = 0;
pub const EXIT_FATAL: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_CANCELLED: i32 = 3;
pub const EXIT_BUDGET: i32 = 4;
pub const EXIT_SECURITY: i32 = 5;
pub const EXIT_HASH_MISMATCH: i32 = 6;

/// Error class returned by tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolErrorClass {
    /// Error the LLM can recover from (file missing, patch conflict, test failure...).
    Recoverable,
    /// Fatal / security error that stops the agent loop.
    Fatal,
}

#[derive(Debug, Error)]
pub enum HarnessError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("usage error: {0}")]
    Usage(String),
    #[error("security violation [{code}]: {msg}")]
    Security { code: String, msg: String },
    #[error("budget exceeded: {0}")]
    Budget(String),
    #[error("cancelled: {0}")]
    Cancelled(String),
    #[error("hash mismatch: {0}")]
    HashMismatch(String),
    #[error("fatal: {0}")]
    Fatal(String),
    #[error("recoverable tool error: {0}")]
    Tool(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("sqlite error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("serialization error: {0}")]
    Toml(String),
}

impl HarnessError {
    pub fn exit_code(&self) -> i32 {
        match self {
            HarnessError::Config(_) | HarnessError::Usage(_) | HarnessError::Toml(_) => EXIT_USAGE,
            HarnessError::Security { .. } => EXIT_SECURITY,
            HarnessError::Budget(_) => EXIT_BUDGET,
            HarnessError::Cancelled(_) => EXIT_CANCELLED,
            HarnessError::HashMismatch(_) => EXIT_HASH_MISMATCH,
            HarnessError::Fatal(_)
            | HarnessError::Io(_)
            | HarnessError::Sql(_)
            | HarnessError::Json(_) => EXIT_FATAL,
            HarnessError::Tool(_) => EXIT_FATAL,
        }
    }

    pub fn security(code: &str, msg: impl Into<String>) -> Self {
        HarnessError::Security {
            code: code.to_string(),
            msg: msg.into(),
        }
    }

    pub fn class(&self) -> ToolErrorClass {
        match self {
            HarnessError::Security { .. } | HarnessError::Fatal(_) | HarnessError::Cancelled(_) => {
                ToolErrorClass::Fatal
            }
            _ => ToolErrorClass::Recoverable,
        }
    }
}

pub type Result<T> = std::result::Result<T, HarnessError>;
