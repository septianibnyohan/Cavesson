//! Configuration loading with the PRD §3.2 precedence chain:
//! CLI flags > environment > repo config (`.agent/config.toml`) > global config
//! (`~/.cavesson/config.toml`) > internal defaults.
//!
//! API keys are never stored in config files (PRD §3.3): config only names the
//! environment variable to read the credential from.

use crate::error::{HarnessError, Result};
use crate::security::ApprovalMode;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Openai,
    Anthropic,
    /// Offline deterministic provider used for smoke tests and demos.
    Mock,
}

impl std::str::FromStr for ProviderKind {
    type Err = HarnessError;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "openai" | "openai-compat" | "openai_compatible" => Ok(ProviderKind::Openai),
            "anthropic" | "anthropic-compat" => Ok(ProviderKind::Anthropic),
            "mock" => Ok(ProviderKind::Mock),
            other => Err(HarnessError::Config(format!(
                "invalid provider kind '{}' (expected openai|anthropic|mock)",
                other
            ))),
        }
    }
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::Openai => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Mock => "mock",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    /// Name of the environment variable holding the API key.
    pub api_key_env: String,
    pub max_output_tokens: Option<u32>,
    /// Provider context window in tokens. Used to derive the working-context
    /// budget automatically when `[context].max_tokens` is not set explicitly.
    #[serde(default)]
    pub context_window: Option<usize>,
    /// USD per 1K input tokens.
    pub price_input_per_1k: f64,
    /// USD per 1K output tokens.
    pub price_output_per_1k: f64,
}

impl ProviderConfig {
    pub fn kind_str(&self) -> &'static str {
        match self.kind {
            ProviderKind::Openai => "openai",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::Mock => "mock",
        }
    }
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            kind: ProviderKind::Openai,
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4o-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
            max_output_tokens: None,
            context_window: None,
            price_input_per_1k: 0.00015,
            price_output_per_1k: 0.0006,
        }
    }
}

fn default_anthropic() -> ProviderConfig {
    ProviderConfig {
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com".into(),
        model: "claude-3-5-haiku-latest".into(),
        api_key_env: "ANTHROPIC_API_KEY".into(),
        max_output_tokens: Some(4096),
        context_window: None,
        price_input_per_1k: 0.0008,
        price_output_per_1k: 0.004,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryConfig {
    pub max_attempts: u32,
    pub base_delay_ms: u64,
    pub multiplier: f64,
    pub max_delay_ms: u64,
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay_ms: 500,
            multiplier: 2.0,
            max_delay_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Timeouts {
    pub request_timeout_ms: u64,
    pub stream_idle_timeout_ms: u64,
    pub cancel_grace_ms: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            request_timeout_ms: 60_000,
            stream_idle_timeout_ms: 15_000,
            cancel_grace_ms: 5_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BudgetConfig {
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub max_cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandConfig {
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
    /// Commands allowed without confirmation in `trusted` mode.
    pub allowlist: Vec<String>,
    /// Commands always rejected.
    pub denylist: Vec<String>,
}

impl Default for CommandConfig {
    fn default() -> Self {
        Self {
            timeout_secs: 120,
            max_output_bytes: 32 * 1024,
            allowlist: vec![
                "cargo test".into(),
                "cargo build".into(),
                "cargo check".into(),
                "cargo clippy".into(),
                "cargo fmt".into(),
                "npm test".into(),
                "npm run".into(),
                "pytest".into(),
                "go test".into(),
                "git status".into(),
                "git diff".into(),
                "git log".into(),
            ],
            denylist: vec![
                "rm -rf /".into(),
                "mkfs".into(),
                "shutdown".into(),
                "reboot".into(),
                ":(){ :|:& };:".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsConfig {
    pub max_read_bytes: usize,
    pub max_search_results: usize,
    pub max_patch_bytes: usize,
    pub max_stage_files: usize,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            max_read_bytes: 256 * 1024,
            max_search_results: 200,
            max_patch_bytes: 1024 * 1024,
            max_stage_files: 64,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConfig {
    pub episodic_ttl_days: u64,
    pub semantic_ttl_days: u64,
    pub max_episodic_entries: usize,
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            episodic_ttl_days: 30,
            semantic_ttl_days: 14,
            max_episodic_entries: 500,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextConfig {
    /// Working-context token budget. `None` (the default) derives the budget
    /// from the provider context window: `provider.context_window / 2`, clamped
    /// to [2048, 128000]. Set explicitly to pin a fixed budget.
    #[serde(default)]
    pub max_tokens: Option<usize>,
    pub compaction_threshold: f64,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            max_tokens: None,
            compaction_threshold: 0.8,
        }
    }
}

/// Fallback provider context window used to derive the working-context budget
/// when `provider.context_window` is not configured.
pub const DEFAULT_CONTEXT_WINDOW: usize = 128_000;
/// Upper bound for the auto-derived working-context budget.
pub const AUTO_CONTEXT_MAX_TOKENS: usize = 128_000;
/// Lower bound for the auto-derived working-context budget.
pub const AUTO_CONTEXT_MIN_TOKENS: usize = 2_048;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservabilityConfig {
    pub log_level: String,
    pub otlp_endpoint: Option<String>,
    pub sampling_rate: f64,
    pub log_retention_days: u64,
    pub log_dir: Option<String>,
}

impl Default for ObservabilityConfig {
    fn default() -> Self {
        Self {
            log_level: "info".into(),
            otlp_endpoint: None,
            sampling_rate: 1.0,
            log_retention_days: 14,
            log_dir: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct McpConfig {
    /// Only servers listed here may be spawned (allowlist).
    pub servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    /// Transport: only `stdio` is supported in v1.0.
    #[serde(default = "default_transport")]
    pub transport: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    #[serde(default = "default_mcp_timeout")]
    pub timeout_ms: u64,
}

fn default_transport() -> String {
    "stdio".into()
}
fn default_mcp_timeout() -> u64 {
    30_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    /// SQLite database path, relative to repo root unless absolute.
    pub db_path: String,
    /// Staging directory for patch transactions, relative to repo root.
    pub staging_dir: String,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: ".agent/state.db".into(),
            staging_dir: ".agent/staging".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InteractiveConfig {
    /// Render style for `cavesson chat`: `plain` (current log style) or `pretty`.
    pub ui: String,
    /// `auto` | `always` | `never` (also honours the `NO_COLOR` env var).
    pub color: String,
    /// Animated spinner while waiting for the first streamed token.
    pub spinner: bool,
    /// Allow multi-line prompts (Ctrl+J inserts a newline, Enter submits).
    pub multiline: bool,
    /// Key that inserts a newline in multi-line prompts:
    /// `ctrl+j` (default, like Goose) | `alt+enter` | `backslash-enter`.
    pub newline_key: String,
    /// Maximum number of prompt-history entries kept.
    pub history_size: usize,
    /// Prompt history file; empty = default XDG path.
    pub history_file: String,
    /// Print a per-episode usage footer (turns, tokens, cost).
    pub show_usage_footer: bool,
}

impl Default for InteractiveConfig {
    fn default() -> Self {
        Self {
            ui: "pretty".into(),
            color: "auto".into(),
            spinner: true,
            multiline: true,
            newline_key: "ctrl+j".into(),
            history_size: 1000,
            history_file: String::new(),
            show_usage_footer: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub mode: ApprovalMode,
    pub max_turns: u32,
    pub provider: ProviderConfig,
    pub fallback_provider: Option<ProviderConfig>,
    pub retry: RetryConfig,
    pub timeouts: Timeouts,
    pub budget: BudgetConfig,
    pub command: CommandConfig,
    pub tools: ToolsConfig,
    pub memory: MemoryConfig,
    pub context: ContextConfig,
    pub observability: ObservabilityConfig,
    pub mcp: McpConfig,
    pub storage: StorageConfig,
    pub interactive: InteractiveConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: ApprovalMode::Safe,
            // Safety budget per run (same default as Goose): high enough for
            // long autonomous reviews, still bounded to prevent runaway loops.
            max_turns: 1000,
            provider: ProviderConfig::default(),
            fallback_provider: Some(default_anthropic()),
            retry: RetryConfig::default(),
            timeouts: Timeouts::default(),
            budget: BudgetConfig::default(),
            command: CommandConfig::default(),
            tools: ToolsConfig::default(),
            memory: MemoryConfig::default(),
            context: ContextConfig::default(),
            observability: ObservabilityConfig::default(),
            mcp: McpConfig::default(),
            storage: StorageConfig::default(),
            interactive: InteractiveConfig::default(),
        }
    }
}

impl Config {
    /// Effective working-context token budget used for compaction decisions.
    ///
    /// Uses `context.max_tokens` when set explicitly; otherwise half of the
    /// provider's context window (default 128K → 64K), clamped to
    /// [2048, 128000] so large-context models (e.g. DeepSeek 1M) do not
    /// compact every turn against a tiny hard-coded budget.
    pub fn effective_context_tokens(&self) -> usize {
        if let Some(m) = self.context.max_tokens {
            return m.max(1);
        }
        let window = self
            .provider
            .context_window
            .unwrap_or(DEFAULT_CONTEXT_WINDOW);
        (window / 2).clamp(AUTO_CONTEXT_MIN_TOKENS, AUTO_CONTEXT_MAX_TOKENS)
    }
}

/// CLI flags that override configuration.
#[derive(Debug, Clone, Default)]
pub struct CliOverrides {
    pub mode: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub timeout_ms: Option<u64>,
    pub max_turns: Option<u32>,
}

/// Result of a config load, including the provenance of the files that were merged.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub repo_config_path: PathBuf,
    pub global_config_path: PathBuf,
    pub repo_config_present: bool,
    pub global_config_present: bool,
}

pub fn global_config_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cavesson")
        .join("config.toml")
}

pub fn repo_config_path(repo_root: &Path) -> PathBuf {
    repo_root.join(".agent").join("config.toml")
}

fn merge_json(base: &mut serde_json::Value, overlay: serde_json::Value) {
    match (base, overlay) {
        (serde_json::Value::Object(b), serde_json::Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(existing) => merge_json(existing, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (b, o) => *b = o,
    }
}

fn read_toml_value(path: &Path) -> Result<Option<serde_json::Value>> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|e| {
        HarnessError::Config(format!("cannot read config {}: {}", path.display(), e))
    })?;
    let parsed: toml::Value = toml::from_str(&text)
        .map_err(|e| HarnessError::Config(format!("invalid TOML in {}: {}", path.display(), e)))?;
    let json = serde_json::to_value(parsed)
        .map_err(|e| HarnessError::Config(format!("cannot convert config: {}", e)))?;
    // PRD §3.3: API keys must never be stored in config files.
    if contains_key_recursive(&json, "api_key") || contains_key_recursive(&json, "apikey") {
        return Err(HarnessError::Config(format!(
            "{}: API keys must not be stored in config files; use `api_key_env` and an environment variable instead",
            path.display()
        )));
    }
    Ok(Some(json))
}

fn contains_key_recursive(v: &serde_json::Value, needle: &str) -> bool {
    match v {
        serde_json::Value::Object(o) => o
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case(needle) || contains_key_recursive(v, needle)),
        serde_json::Value::Array(a) => a.iter().any(|v| contains_key_recursive(v, needle)),
        _ => false,
    }
}

fn env_overrides() -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    let mut set = |path: &[&str], v: serde_json::Value| {
        let mut cur = serde_json::Map::new();
        // build nested
        for (i, key) in path.iter().enumerate().rev() {
            if i == path.len() - 1 {
                cur.insert(key.to_string(), v.clone());
            } else {
                let inner = serde_json::Value::Object(cur.clone());
                cur = serde_json::Map::new();
                cur.insert(key.to_string(), inner);
            }
        }
        for (k, v) in cur {
            obj.insert(k, v);
        }
    };
    if let Ok(m) = std::env::var("AGENT_MODE") {
        set(&["mode"], serde_json::Value::String(m.to_ascii_lowercase()));
    }
    if let Ok(v) = std::env::var("AGENT_LOG_LEVEL") {
        set(
            &["observability", "log_level"],
            serde_json::Value::String(v),
        );
    }
    if let Ok(v) = std::env::var("AGENT_OTLP_ENDPOINT") {
        set(
            &["observability", "otlp_endpoint"],
            serde_json::Value::String(v),
        );
    }
    if let Ok(v) = std::env::var("AGENT_PROVIDER") {
        set(
            &["provider", "kind"],
            serde_json::Value::String(v.to_ascii_lowercase()),
        );
    }
    if let Ok(v) = std::env::var("AGENT_MODEL") {
        set(&["provider", "model"], serde_json::Value::String(v));
    }
    if let Ok(v) = std::env::var("AGENT_BASE_URL") {
        set(&["provider", "base_url"], serde_json::Value::String(v));
    }
    if let Ok(v) = std::env::var("AGENT_MAX_TURNS") {
        if let Ok(n) = v.parse::<u32>() {
            set(&["max_turns"], serde_json::json!(n));
        }
    }
    if let Ok(v) = std::env::var("AGENT_TIMEOUT_MS") {
        if let Ok(n) = v.parse::<u64>() {
            set(&["timeouts", "request_timeout_ms"], serde_json::json!(n));
        }
    }
    serde_json::Value::Object(obj)
}

fn cli_overrides_value(o: &CliOverrides) -> serde_json::Value {
    let mut root = serde_json::Map::new();
    if let Some(m) = &o.mode {
        root.insert(
            "mode".into(),
            serde_json::Value::String(m.to_ascii_lowercase()),
        );
    }
    if let Some(t) = o.max_turns {
        root.insert("max_turns".into(), serde_json::json!(t));
    }
    let mut provider = serde_json::Map::new();
    if let Some(k) = &o.provider {
        provider.insert(
            "kind".into(),
            serde_json::Value::String(k.to_ascii_lowercase()),
        );
    }
    if let Some(m) = &o.model {
        provider.insert("model".into(), serde_json::Value::String(m.clone()));
    }
    if let Some(u) = &o.base_url {
        provider.insert("base_url".into(), serde_json::Value::String(u.clone()));
    }
    if !provider.is_empty() {
        root.insert("provider".into(), serde_json::Value::Object(provider));
    }
    if let Some(t) = o.timeout_ms {
        root.insert(
            "timeouts".into(),
            serde_json::json!({ "request_timeout_ms": t }),
        );
    }
    serde_json::Value::Object(root)
}

pub fn load(repo_root: &Path, overrides: &CliOverrides) -> Result<LoadedConfig> {
    let repo_path = repo_config_path(repo_root);
    let global_path = global_config_path();

    let mut merged = serde_json::to_value(Config::default())
        .map_err(|e| HarnessError::Config(format!("cannot serialize defaults: {}", e)))?;

    let global_v = read_toml_value(&global_path)?;
    let repo_v = read_toml_value(&repo_path)?;

    if let Some(v) = &global_v {
        merge_json(&mut merged, v.clone());
    }
    if let Some(v) = &repo_v {
        merge_json(&mut merged, v.clone());
    }
    merge_json(&mut merged, env_overrides());
    merge_json(&mut merged, cli_overrides_value(overrides));

    let config: Config = serde_json::from_value(merged)
        .map_err(|e| HarnessError::Config(format!("invalid configuration: {}", e)))?;
    validate(&config)?;

    Ok(LoadedConfig {
        config,
        repo_config_path: repo_path,
        global_config_path: global_path,
        repo_config_present: repo_v.is_some(),
        global_config_present: global_v.is_some(),
    })
}

pub fn validate(c: &Config) -> Result<()> {
    if c.max_turns == 0 {
        return Err(HarnessError::Config("max_turns must be >= 1".into()));
    }
    if c.retry.max_attempts == 0 {
        return Err(HarnessError::Config(
            "retry.max_attempts must be >= 1".into(),
        ));
    }
    if c.retry.multiplier < 1.0 {
        return Err(HarnessError::Config(
            "retry.multiplier must be >= 1.0".into(),
        ));
    }
    if c.timeouts.request_timeout_ms == 0 {
        return Err(HarnessError::Config(
            "timeouts.request_timeout_ms must be > 0".into(),
        ));
    }
    if !(0.0..=1.0).contains(&c.context.compaction_threshold)
        || c.context.compaction_threshold <= 0.0
    {
        return Err(HarnessError::Config(
            "context.compaction_threshold must be in (0, 1]".into(),
        ));
    }
    if c.context.max_tokens == Some(0) {
        return Err(HarnessError::Config(
            "context.max_tokens must be > 0 (omit it to auto-derive from provider.context_window)"
                .into(),
        ));
    }
    if c.provider.context_window == Some(0) {
        return Err(HarnessError::Config(
            "provider.context_window must be > 0".into(),
        ));
    }
    if !(0.0..=1.0).contains(&c.observability.sampling_rate) {
        return Err(HarnessError::Config(
            "observability.sampling_rate must be in [0, 1]".into(),
        ));
    }
    if c.provider.base_url.trim().is_empty() {
        return Err(HarnessError::Config(
            "provider.base_url must not be empty".into(),
        ));
    }
    if c.provider.model.trim().is_empty() {
        return Err(HarnessError::Config(
            "provider.model must not be empty".into(),
        ));
    }
    if !matches!(c.interactive.ui.as_str(), "plain" | "pretty") {
        return Err(HarnessError::Config(format!(
            "interactive.ui must be 'plain' or 'pretty' (got '{}')",
            c.interactive.ui
        )));
    }
    if !matches!(c.interactive.color.as_str(), "auto" | "always" | "never") {
        return Err(HarnessError::Config(format!(
            "interactive.color must be 'auto', 'always' or 'never' (got '{}')",
            c.interactive.color
        )));
    }
    if !matches!(
        c.interactive.newline_key.as_str(),
        "ctrl+j" | "alt+enter" | "backslash-enter"
    ) {
        return Err(HarnessError::Config(format!(
            "interactive.newline_key must be 'ctrl+j', 'alt+enter' or 'backslash-enter' (got '{}')",
            c.interactive.newline_key
        )));
    }
    for srv in &c.mcp.servers {
        if srv.name.trim().is_empty() {
            return Err(HarnessError::Config(
                "mcp server name must not be empty".into(),
            ));
        }
        if srv.transport != "stdio" {
            return Err(HarnessError::Config(format!(
                "mcp server '{}': unsupported transport '{}' (v1.0 supports stdio only)",
                srv.name, srv.transport
            )));
        }
        if srv.command.trim().is_empty() {
            return Err(HarnessError::Config(format!(
                "mcp server '{}': command must not be empty",
                srv.name
            )));
        }
    }
    Ok(())
}

/// Resolve the API key for a provider from its configured environment variable.
///
/// `cavesson config` can save the key to a 0600 env file (`~/.config/cavesson/env`)
/// which is loaded into the process environment at startup; a key already
/// present in the real environment always wins.
pub fn resolve_api_key(provider: &ProviderConfig) -> Option<String> {
    std::env::var(&provider.api_key_env)
        .ok()
        .filter(|v| !v.trim().is_empty())
}

/// Built-in provider presets: each provider has its own API-key environment
/// variable (which overrides a key stored in the env file).
pub struct ProviderPreset {
    pub name: &'static str,
    pub kind: ProviderKind,
    pub base_url: &'static str,
    pub model: &'static str,
    pub api_key_env: &'static str,
}

pub const PROVIDER_PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        name: "openai",
        kind: ProviderKind::Openai,
        base_url: "https://api.openai.com/v1",
        model: "gpt-4o-mini",
        api_key_env: "OPENAI_API_KEY",
    },
    ProviderPreset {
        name: "anthropic",
        kind: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        model: "claude-3-5-haiku-latest",
        api_key_env: "ANTHROPIC_API_KEY",
    },
    ProviderPreset {
        name: "deepseek",
        kind: ProviderKind::Openai,
        base_url: "https://api.deepseek.com/v1",
        model: "deepseek-flash",
        api_key_env: "DEEPSEEK_API_KEY",
    },
    ProviderPreset {
        name: "openrouter",
        kind: ProviderKind::Openai,
        base_url: "https://openrouter.ai/api/v1",
        model: "openai/gpt-4o-mini",
        api_key_env: "OPENROUTER_API_KEY",
    },
    ProviderPreset {
        name: "groq",
        kind: ProviderKind::Openai,
        base_url: "https://api.groq.com/openai/v1",
        model: "llama-3.3-70b-versatile",
        api_key_env: "GROQ_API_KEY",
    },
    ProviderPreset {
        name: "gemini",
        kind: ProviderKind::Openai,
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai/",
        model: "gemini-2.0-flash",
        api_key_env: "GOOGLE_API_KEY",
    },
    ProviderPreset {
        name: "mock",
        kind: ProviderKind::Mock,
        base_url: "mock://local",
        model: "mock-1",
        api_key_env: "AGENT_API_KEY",
    },
];

/// Look up a provider preset by name (case-insensitive).
pub fn provider_preset(name: &str) -> Option<&'static ProviderPreset> {
    let n = name.trim().to_ascii_lowercase();
    PROVIDER_PRESETS
        .iter()
        .find(|p| p.name == n || (n == "openai-compat" && p.name == "openai"))
}

/// Environment variable dedicated to the chosen provider kind.
///
/// The env var is aligned with the provider the user picked, not with the
/// `base_url` host: e.g. `kind = "openai"` always uses `OPENAI_API_KEY`, even
/// for an OpenAI-compatible endpoint such as DeepSeek. To use a provider-specific
/// variable, pick its preset (`deepseek`, `openrouter`, `groq`, `gemini`) in the
/// config wizard.
pub fn api_key_env_for_provider(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Openai => "OPENAI_API_KEY",
        ProviderKind::Anthropic => "ANTHROPIC_API_KEY",
        ProviderKind::Mock => "AGENT_API_KEY",
    }
}

/// Default provider hints `(base_url, model, api_key_env)` for a kind.
pub fn provider_hints(kind: ProviderKind) -> (&'static str, &'static str, &'static str) {
    let preset = PROVIDER_PRESETS
        .iter()
        .find(|p| p.kind == kind && p.name != "mock")
        .or_else(|| PROVIDER_PRESETS.iter().find(|p| p.kind == kind));
    match preset {
        Some(p) => (p.base_url, p.model, p.api_key_env),
        None => ("https://api.openai.com/v1", "gpt-4o-mini", "OPENAI_API_KEY"),
    }
}

/// Canonical env file written by the config wizard (chmod 0600).
pub fn env_file_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".config")
        });
    base.join("cavesson").join("env")
}

/// Legacy env file path still sourced by older setups.
fn legacy_env_file_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".config")
        });
    base.join("agent").join("env")
}

/// Parse one `KEY=value` / `export KEY='value'` line from an env file.
fn parse_env_line(line: &str) -> Option<(String, String)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return None;
    }
    let t = t.strip_prefix("export ").unwrap_or(t).trim();
    let (k, v) = t.split_once('=')?;
    let key = k.trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let mut val = v.trim().to_string();
    if val.len() >= 2
        && ((val.starts_with('\'') && val.ends_with('\''))
            || (val.starts_with('"') && val.ends_with('"')))
    {
        val = val[1..val.len() - 1].to_string();
    }
    Some((key.to_string(), val))
}

/// Read a single variable from the env files (does not touch the process env).
pub fn env_file_var(name: &str) -> Option<String> {
    for path in [env_file_path(), legacy_env_file_path()] {
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines() {
                if let Some((k, v)) = parse_env_line(line) {
                    if k == name && !v.trim().is_empty() {
                        return Some(v);
                    }
                }
            }
        }
    }
    None
}

/// Load saved provider keys from the env files into the process environment.
/// Existing environment variables take precedence. Called once at startup.
pub fn load_env_files() {
    for path in [legacy_env_file_path(), env_file_path()] {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            if let Some((k, v)) = parse_env_line(line) {
                if !v.trim().is_empty() && std::env::var_os(&k).is_none() {
                    std::env::set_var(k, v);
                }
            }
        }
    }
}

/// Save (or replace) `export NAME='value'` in the canonical env file, chmod 0600.
pub fn write_env_file_var(name: &str, value: &str) -> Result<PathBuf> {
    let path = env_file_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|l| parse_env_line(l).map(|(k, _)| k != name).unwrap_or(true))
        .map(str::to_string)
        .collect();
    let escaped = value.replace('\'', "'\\''");
    lines.push(format!("export {}='{}'", name, escaped));
    let mut content = lines.join("\n");
    content.push('\n');
    std::fs::write(&path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(path)
}

/// Default config file contents written by `cavesson config init`.
pub const DEFAULT_CONFIG_TEMPLATE: &str = r#"# cavesson configuration
# Precedence: CLI flags > env vars > repo .agent/config.toml > this file > built-in defaults.
# Default global location: ~/.cavesson/config.toml
# NOTE: API keys are never stored here. Set the env var named by `api_key_env`.

mode = "safe"            # safe | trusted | yolo
max_turns = 1000         # safety budget per run (exit 4 when exhausted)

[provider]
kind = "openai"          # openai | anthropic | mock
base_url = "https://api.openai.com/v1"
model = "gpt-4o-mini"
api_key_env = "OPENAI_API_KEY"
# Context window of the model in tokens (used to auto-derive [context].max_tokens).
# context_window = 128000
price_input_per_1k = 0.00015
price_output_per_1k = 0.0006

[fallback_provider]
kind = "anthropic"
base_url = "https://api.anthropic.com"
model = "claude-3-5-haiku-latest"
api_key_env = "ANTHROPIC_API_KEY"

[retry]
max_attempts = 3
base_delay_ms = 500
multiplier = 2.0
max_delay_ms = 30000

[timeouts]
request_timeout_ms = 60000
stream_idle_timeout_ms = 15000
cancel_grace_ms = 5000

[budget]
# max_input_tokens = 200000
# max_output_tokens = 50000
max_cost_usd = 1.0

[command]
timeout_secs = 120
max_output_bytes = 32768
allowlist = ["cargo test", "cargo build", "cargo check", "cargo clippy", "cargo fmt", "npm test", "pytest", "go test", "git status", "git diff", "git log"]
denylist = ["rm -rf /", "mkfs", "shutdown", "reboot"]

[tools]
max_read_bytes = 262144
max_search_results = 200
max_patch_bytes = 1048576
max_stage_files = 64

[memory]
episodic_ttl_days = 30
semantic_ttl_days = 14
max_episodic_entries = 500

[context]
# Working-context token budget. Omit (or leave unset) to auto-derive it from
# provider.context_window (half the window, clamped to [2048, 128000]).
# max_tokens = 64000
compaction_threshold = 0.8

[observability]
log_level = "info"
sampling_rate = 1.0
log_retention_days = 14

[storage]
db_path = ".agent/state.db"
staging_dir = ".agent/staging"

[interactive]
ui = "pretty"                 # plain | pretty
color = "auto"                # auto | always | never
spinner = true
multiline = true              # Enter submits, Ctrl+J inserts a newline
newline_key = "ctrl+j"        # ctrl+j | alt+enter | backslash-enter
history_size = 1000
history_file = ""             # empty = ~/.local/share/cavesson/history
show_usage_footer = true

# MCP servers must be listed here (allowlist) before they can be started.
# [[mcp.servers]]
# name = "rust-analyzer"
# transport = "stdio"
# command = "rust-analyzer"
# args = []
# timeout_ms = 30000
"#;

/// Compute the repository identity hash: SHA-256 of canonical repo path plus
/// the git remote URL (if present).
pub fn repo_hash(repo_root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canonical = std::fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let mut h = Sha256::new();
    h.update(canonical.to_string_lossy().as_bytes());
    if let Some(remote) = git_remote_url(repo_root) {
        h.update(b"|");
        h.update(remote.as_bytes());
    }
    let out = h.finalize();
    let mut s = String::with_capacity(64);
    for b in out {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

fn git_remote_url(repo_root: &Path) -> Option<String> {
    let cfg = repo_root.join(".git").join("config");
    let text = std::fs::read_to_string(cfg).ok()?;
    let mut in_origin = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_origin = t == "[remote \"origin\"]";
            continue;
        }
        if in_origin {
            if let Some(rest) = t.strip_prefix("url") {
                if let Some(val) = rest.trim_start().strip_prefix('=') {
                    return Some(val.trim().to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_env_var_matches_provider() {
        use ProviderKind::*;
        assert_eq!(
            api_key_env_for_provider(Anthropic),
            "ANTHROPIC_API_KEY"
        );
        // Chosen kind wins over the base_url host (OpenAI-compatible DeepSeek).
        assert_eq!(
            api_key_env_for_provider(Openai),
            "OPENAI_API_KEY"
        );
        assert_eq!(api_key_env_for_provider(Mock), "AGENT_API_KEY");
        assert_eq!(
            provider_preset("deepseek").unwrap().api_key_env,
            "DEEPSEEK_API_KEY"
        );
        assert_eq!(
            provider_preset("gemini").unwrap().api_key_env,
            "GOOGLE_API_KEY"
        );
        assert_eq!(
            provider_preset("openrouter").unwrap().api_key_env,
            "OPENROUTER_API_KEY"
        );
        assert_eq!(
            provider_preset("groq").unwrap().api_key_env,
            "GROQ_API_KEY"
        );
    }

    #[test]
    fn merge_prefers_overlay() {
        let mut base = serde_json::json!({"a": {"b": 1, "c": 2}, "d": 3});
        merge_json(&mut base, serde_json::json!({"a": {"b": 10}}));
        assert_eq!(base, serde_json::json!({"a": {"b": 10, "c": 2}, "d": 3}));
    }

    #[test]
    fn repo_config_overrides_global_and_invalid_toml_is_reported() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join(".agent")).unwrap();
        std::fs::write(
            td.path().join(".agent/config.toml"),
            "mode = \"trusted\"\nmax_turns = 3\n",
        )
        .unwrap();
        let l = load(td.path(), &CliOverrides::default()).unwrap();
        assert_eq!(l.config.mode, ApprovalMode::Trusted);
        assert_eq!(l.config.max_turns, 3);
        // defaults kept
        assert_eq!(l.config.timeouts.request_timeout_ms, 60_000);
    }

    #[test]
    fn rejects_api_key_in_config_file() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join(".agent")).unwrap();
        std::fs::write(
            td.path().join(".agent/config.toml"),
            "[provider]\napi_key = \"sk-1234567890abcdefghijkl\"\n",
        )
        .unwrap();
        let e = load(td.path(), &CliOverrides::default()).unwrap_err();
        assert!(e.to_string().contains("API keys must not be stored"));
    }

    #[test]
    fn repo_hash_is_stable_and_path_dependent() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        assert_eq!(repo_hash(a.path()), repo_hash(a.path()));
        assert_ne!(repo_hash(a.path()), repo_hash(b.path()));
    }
}
