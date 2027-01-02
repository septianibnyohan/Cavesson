//! [`Agent`] construction and small shared helpers.

use super::*;
use crate::config::{repo_hash as compute_repo_hash, Config};
use crate::error::HarnessError;
use crate::llm::build_provider;
use crate::mcp::McpHub;
use crate::memory::MemoryManager;
use crate::security::WorkspaceJail;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

impl Agent {
    /// Build a runner from configuration: providers, router, MCP hub, store, jail.
    pub async fn build(
        repo_root: &Path,
        config: Config,
        approver: Arc<dyn Approver>,
        cancel: CancellationToken,
        ui: Ui,
    ) -> Result<Self> {
        let root = std::fs::canonicalize(repo_root).map_err(|e| {
            HarnessError::Config(format!(
                "cannot resolve repo root {}: {}",
                repo_root.display(),
                e
            ))
        })?;
        let jail = WorkspaceJail::new(&root)?;
        let repo_hash = compute_repo_hash(&root);

        let db_path = if Path::new(&config.storage.db_path).is_absolute() {
            PathBuf::from(&config.storage.db_path)
        } else {
            root.join(&config.storage.db_path)
        };
        let store = Arc::new(Store::open(&db_path)?);

        let redactor = Arc::new(SecretRedactor::new());

        let req_timeout = Duration::from_millis(config.timeouts.request_timeout_ms);
        let idle_timeout = Duration::from_millis(config.timeouts.stream_idle_timeout_ms);
        let primary = build_provider(&config.provider, req_timeout, idle_timeout);
        let fallback =
            usable_fallback(&config).map(|f| build_provider(f, req_timeout, idle_timeout));
        let router = Arc::new(ModelRouter::new(
            primary,
            fallback,
            config.retry.clone(),
            config.budget.clone(),
        ));

        let mut registry = ToolRegistry::builtin();
        let mut mcp = McpHub::empty().await;
        if !config.mcp.servers.is_empty() {
            mcp = McpHub::connect_all(&config.mcp.servers, redactor.clone()).await;
            for spec in mcp.tool_specs() {
                registry.register_mcp_tool(spec.name, spec.parameters);
            }
        }

        let otlp = OtlpExporter::new(
            config.observability.otlp_endpoint.clone(),
            config.observability.sampling_rate,
        );

        Ok(Self {
            config,
            repo_root: root,
            repo_hash,
            status: Arc::new(crate::agent::status::StatusReporter::new()),
            store,
            redactor,
            jail,
            registry,
            router,
            mcp,
            approver,
            cancel: CancelHandle::new(cancel),
            ui,
            otlp,
        })
    }

    pub(crate) fn tool_ctx(&self) -> ToolContext {
        ToolContext {
            jail: self.jail.clone(),
            repo_root: self.repo_root.clone(),
            config: Arc::new(self.config.clone()),
            redactor: self.redactor.clone(),
            cancel: self.cancel.current(),
        }
    }

    pub(crate) fn memory(&self) -> MemoryManager {
        MemoryManager::new(
            self.store.clone(),
            self.repo_hash.clone(),
            self.config.memory.episodic_ttl_days,
            self.config.memory.max_episodic_entries,
        )
    }

    pub(crate) fn system_prompt(&self, prompt: &str) -> String {
        let memory = self.memory().render_for_prompt(prompt, 5);
        format!(
            "You are cavesson, a precise and careful coding agent working inside a local repository.\n\
             Repository root: {root}\n\
             Approval mode: {mode}\n\
             Rules:\n\
             - Inspect files before editing (read_file, search_code, list_dir).\n\
             - Only change files with apply_patch using unified diffs with repo-relative paths and `--- a/`/`+++ b/` headers.\n\
             - Every path must stay inside the repository root.\n\
             - Verify your work with run_command (build/tests) before claiming success.\n\
             - Keep answers concise; explain what you changed and what you verified.\n\
             {memory}",
            root = self.repo_root.display(),
            mode = self.config.mode,
            memory = if memory.is_empty() { String::new() } else { format!("Relevant memory:\n{}", memory) },
        )
    }

    pub(crate) fn append_event(
        &self,
        session_id: &str,
        turn: Option<u32>,
        event_type: &str,
        tool_call_id: Option<&str>,
        status: Option<&str>,
        payload: Value,
    ) -> Result<i64> {
        let safe = self.redactor.redact_json(&payload);
        self.store
            .append_event(session_id, turn, event_type, tool_call_id, status, &safe)
    }
}
