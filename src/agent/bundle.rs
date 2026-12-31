//! Session bundle loading and provider/router construction helpers.

use super::*;
use crate::config::Config;
use crate::error::HarnessError;
use crate::llm::{build_provider, ModelRouter};
use crate::security::SecretRedactor;
use crate::store::Store;
use crate::tools::run_command_sandboxed;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Convenience helper used by tests/CLI: run a single sandboxed command
/// (re-exported for the replay live mode).
pub async fn run_command_for_replay(
    command: &str,
    cwd: &Path,
    timeout_secs: u64,
    max_bytes: usize,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> Result<Value> {
    run_command_sandboxed(command, cwd, timeout_secs, max_bytes, redactor, cancel).await
}

/// Full persisted state of one session.
pub type SessionBundle = (
    SessionRecord,
    Vec<EventRecord>,
    Vec<LlmTraceRecord>,
    Vec<ToolCallRecord>,
    Vec<CheckpointRecord>,
);

/// Load an existing session's full data for `replay`.
pub fn load_session_bundle(store: &Store, session_id: &str) -> Result<SessionBundle> {
    let session = store
        .get_session(session_id)?
        .ok_or_else(|| HarnessError::Usage(format!("session '{}' not found", session_id)))?;
    Ok((
        session,
        store.list_events(session_id)?,
        store.list_llm_traces(session_id)?,
        store.list_tool_calls(session_id)?,
        store.list_checkpoints(session_id)?,
    ))
}

/// The fallback provider is only wired in when it can actually be used:
/// `mock` needs no credentials; remote providers need their API key env var set.
pub fn usable_fallback(config: &Config) -> Option<&crate::config::ProviderConfig> {
    config.fallback_provider.as_ref().filter(|f| {
        f.kind == crate::config::ProviderKind::Mock || crate::config::resolve_api_key(f).is_some()
    })
}

/// Helper to construct a router for tests without spinning up a full Agent.
pub fn build_router(config: &Config) -> Arc<ModelRouter> {
    let req_timeout = Duration::from_millis(config.timeouts.request_timeout_ms);
    let idle = Duration::from_millis(config.timeouts.stream_idle_timeout_ms);
    let primary = build_provider(&config.provider, req_timeout, idle);
    let fallback = usable_fallback(config).map(|f| build_provider(f, req_timeout, idle));
    Arc::new(ModelRouter::new(
        primary,
        fallback,
        config.retry.clone(),
        config.budget.clone(),
    ))
}
