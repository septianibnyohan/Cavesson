//! Command-line interface type definitions (clap).

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "cavesson",
    version,
    about = "Cavesson — deterministic, secure, crash-recoverable AI coding agent harness",
    long_about = None
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Commands {
    /// Start a new agent session for a prompt
    Run {
        #[arg(long)]
        prompt: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        max_turns: Option<u32>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        /// Approve all confirmation prompts automatically (non-interactive)
        #[arg(long, alias = "yes")]
        approve_pending: bool,
    },
    /// Start an interactive chat loop (multi-episode session, Enter=send, Ctrl+J=newline)
    Chat {
        /// Continue an existing chat session by id
        #[arg(long)]
        session: Option<String>,
        /// Continue the most recent chat session in this repository
        #[arg(long = "continue", alias = "continue-last", alias = "resume-last")]
        continue_last: bool,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        max_turns: Option<u32>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        /// Approve all confirmation prompts automatically (non-interactive)
        #[arg(long, alias = "yes")]
        approve_pending: bool,
    },
    /// Full-screen terminal UI (launches the `cavesson-tui` binary from `tui/`)
    Tui {
        /// Arguments passed through to `cavesson-tui` (try `cavesson tui --help`)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Resume an interrupted session from its latest checkpoint
    Resume {
        session_id: String,
        #[arg(long, alias = "yes")]
        approve_pending: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        max_turns: Option<u32>,
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Replay a completed session (mock = offline, live = re-calls the provider)
    Replay {
        session_id: String,
        #[arg(long, default_value = "mock")]
        mode: String,
        #[arg(long)]
        verify_hash: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect or prune stored sessions
    Sessions {
        #[command(subcommand)]
        command: SessionsCmd,
    },
    /// Manage configuration (~/.cavesson/config.toml and .agent/config.toml)
    ///
    /// Without a subcommand, runs an interactive `[provider]` setup wizard
    /// (kind, base_url, model, api_key).
    Config {
        /// Update the repo-local .agent/config.toml (default when it exists)
        #[arg(long, conflicts_with = "global")]
        repo: bool,
        /// Update the global ~/.cavesson/config.toml even if a repo config exists
        #[arg(long)]
        global: bool,
        #[command(subcommand)]
        command: Option<ConfigCmd>,
    },
    /// Manage external MCP servers (stdio allowlist)
    Mcp {
        #[command(subcommand)]
        command: McpCmd,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum SessionsCmd {
    /// List all sessions
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show session details, checkpoints, events and tool calls
    Inspect {
        session_id: String,
        #[arg(long)]
        json: bool,
    },
    /// Delete sessions older than a duration (e.g. 30d, 12h)
    Prune {
        #[arg(long, default_value = "30d")]
        older_than: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum ConfigCmd {
    /// Write the default config to ~/.cavesson/config.toml (or .agent/config.toml with --repo)
    Init {
        #[arg(long)]
        force: bool,
        /// Write the repo-local .agent/config.toml instead of the global ~/.cavesson/config.toml
        #[arg(long)]
        repo: bool,
    },
    /// Validate the effective configuration
    Validate,
    /// Show the effective configuration and its sources
    Show {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum McpCmd {
    /// List configured (allowlisted) MCP servers
    List,
    /// Add an MCP server to the repo config allowlist
    Add {
        name: String,
        #[arg(long)]
        command: String,
        #[arg(long = "arg")]
        args: Vec<String>,
        #[arg(long, default_value_t = 30000)]
        timeout_ms: u64,
    },
    /// Start a server, perform the MCP handshake and list its tools
    Test { name: String },
    /// Remove a server from the allowlist
    Remove { name: String },
}
