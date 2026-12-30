//! `cavesson` — Cavesson AI agent harness CLI (PRD §3).

use cavesson::agent::{
    Agent, Approver, AutoApprover, DenyApprover, InteractiveApprover, RunOptions, RunOutcome, Ui,
};
use cavesson::config::{self, CliOverrides, Config};
use cavesson::error::{HarnessError, Result, EXIT_CANCELLED, EXIT_FATAL, EXIT_OK, EXIT_USAGE};
use cavesson::mcp;
use cavesson::observe;
use cavesson::replay::{self, ReplayMode};
use cavesson::security::{ApprovalMode, SecretRedactor};
use cavesson::store::Store;
use clap::{Parser, Subcommand};
use serde_json::json;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Parser, Debug)]
#[command(
    name = "cavesson",
    version,
    about = "Cavesson — deterministic, secure, crash-recoverable AI coding agent harness",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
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
enum SessionsCmd {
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
enum ConfigCmd {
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
enum McpCmd {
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

// ---------------------------------------------------------------------------
// Interactive `cavesson config` provider wizard
// ---------------------------------------------------------------------------

fn prompt_config_line(prompt: &str) -> Result<String> {
    use std::io::Write;
    print!("{}", prompt);
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let n = std::io::stdin().read_line(&mut line)?;
    if n == 0 {
        return Err(HarnessError::Usage(
            "config wizard needs interactive input; use `cavesson config init|show|validate` for non-interactive use"
                .into(),
        ));
    }
    Ok(line
        .trim_end_matches(|c| c == '\r' || c == '\n')
        .to_string())
}

/// Read a secret without echoing its characters. When stdin is a terminal the
/// input is masked (`*` per character) so typing and pasting (Ctrl+Shift+V /
/// middle-click, bracketed paste) give visible feedback; backspace edits and
/// Ctrl+C cancels. Non-TTY input (pipes/tests) is read as a normal line.
fn prompt_config_secret(prompt: &str) -> Result<String> {
    use std::io::{Read, Write};
    if !std::io::stdin().is_terminal() {
        return prompt_config_line(prompt);
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        struct Guard {
            fd: i32,
            orig: libc::termios,
        }
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    libc::tcsetattr(self.fd, libc::TCSANOW, &self.orig);
                }
            }
        }

        let stdin = std::io::stdin();
        let fd = stdin.as_raw_fd();
        let mut term = std::mem::MaybeUninit::<libc::termios>::uninit();
        let ok = unsafe { libc::tcgetattr(fd, term.as_mut_ptr()) == 0 };
        if !ok {
            return prompt_config_line(prompt);
        }
        let orig = unsafe { term.assume_init() };
        let mut raw = orig;
        raw.c_lflag &= !(libc::ECHO | libc::ICANON | libc::ISIG | libc::IEXTEN);
        raw.c_iflag &= !(libc::IXON | libc::ICRNL);
        let guard = Guard { fd, orig };
        unsafe {
            libc::tcsetattr(fd, libc::TCSANOW, &raw);
        }

        print!("{}", prompt);
        let _ = std::io::stdout().flush();
        // Ask the terminal to wrap pasted text in bracketed-paste markers so we
        // can strip the control sequences instead of treating them as input.
        print!("\x1b[?2004h");
        let _ = std::io::stdout().flush();

        let mut buf: Vec<u8> = Vec::new();
        let mut input = stdin.lock();
        let mut byte = [0u8; 1];
        let mut esc = false;
        let mut esc_seq = false;
        loop {
            match input.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    let b = byte[0];
                    if esc {
                        // Consume the rest of an escape / bracketed-paste marker.
                        if b == b'[' {
                            esc = false;
                            esc_seq = true;
                        } else {
                            esc = false;
                        }
                        continue;
                    }
                    if esc_seq {
                        if (0x40..=0x7e).contains(&b) {
                            esc_seq = false;
                        }
                        continue;
                    }
                    match b {
                        0x1b => {
                            esc = true;
                            continue;
                        }
                        0x03 => {
                            // Ctrl+C: cancel and restore terminal.
                            print!("\x1b[?2004l\r\n");
                            let _ = std::io::stdout().flush();
                            drop(guard);
                            return Err(HarnessError::Usage("config cancelled".into()));
                        }
                        b'\r' | b'\n' => break,
                        0x7f | 0x08 => {
                            if !buf.is_empty() {
                                // Remove one UTF-8 character.
                                let mut i = buf.len() - 1;
                                while i > 0 && (buf[i] & 0xc0) == 0x80 {
                                    i -= 1;
                                }
                                buf.truncate(i);
                                print!("\x08 \x08");
                                let _ = std::io::stdout().flush();
                            }
                            continue;
                        }
                        0x04 => {
                            if buf.is_empty() {
                                break;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    if b >= 0x20 || b == b'\t' {
                        buf.push(b);
                        print!("*");
                        let _ = std::io::stdout().flush();
                    }
                }
                Err(_) => break,
            }
        }
        print!("\x1b[?2004l\r\n");
        let _ = std::io::stdout().flush();
        drop(guard);
        return Ok(String::from_utf8_lossy(&buf).trim().to_string());
    }
    #[cfg(not(unix))]
    prompt_config_line(prompt)
}

fn choose_api_key_env(
    kind: config::ProviderKind,
    preset: Option<&config::ProviderPreset>,
) -> String {
    // Align to the provider the user picked: a named preset has its own env
    // var, otherwise the transport kind decides (openai -> OPENAI_API_KEY, ...).
    match preset {
        Some(p) => p.api_key_env.to_string(),
        None => config::api_key_env_for_provider(kind).to_string(),
    }
}

fn write_provider_config(
    path: &Path,
    kind: config::ProviderKind,
    base_url: &str,
    model: &str,
    api_key_env: &str,
) -> Result<()> {
    let mut value: toml::Value = if path.exists() {
        let text = std::fs::read_to_string(path)?;
        toml::from_str(&text).map_err(|e| {
            HarnessError::Config(format!("invalid TOML in {}: {}", path.display(), e))
        })?
    } else {
        toml::from_str(config::DEFAULT_CONFIG_TEMPLATE)
            .map_err(|e| HarnessError::Config(format!("cannot build default config: {}", e)))?
    };
    let root_tbl = value
        .as_table_mut()
        .ok_or_else(|| HarnessError::Config("config root must be a table".into()))?;
    let provider = root_tbl
        .entry("provider".to_string())
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let ptbl = provider
        .as_table_mut()
        .ok_or_else(|| HarnessError::Config("[provider] must be a table".into()))?;
    ptbl.insert(
        "kind".to_string(),
        toml::Value::String(kind.as_str().to_string()),
    );
    ptbl.insert(
        "base_url".to_string(),
        toml::Value::String(base_url.to_string()),
    );
    ptbl.insert("model".to_string(), toml::Value::String(model.to_string()));
    ptbl.insert(
        "api_key_env".to_string(),
        toml::Value::String(api_key_env.to_string()),
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = toml::to_string_pretty(&value)
        .map_err(|e| HarnessError::Config(format!("cannot serialize config: {}", e)))?;
    std::fs::write(path, text)?;
    Ok(())
}

fn run_config_wizard(root: &Path, want_repo: bool, want_global: bool) -> Result<i32> {
    let loaded = config::load(root, &CliOverrides::default())?;
    let current = loaded.config.provider.clone();
    let repo_path = config::repo_config_path(root);
    let global_path = config::global_config_path();
    let target = if want_repo {
        repo_path.clone()
    } else if want_global {
        global_path.clone()
    } else if repo_path.exists() {
        repo_path.clone()
    } else {
        global_path.clone()
    };

    println!(
        "cavesson config — interactive provider setup ({})",
        target.display()
    );
    if target == global_path && repo_path.exists() {
        println!(
            "note: {} exists and overrides global values in this repo (use `cavesson config --repo` to edit it)",
            repo_path.display()
        );
    }
    println!("[provider]");

    let kind_default = current.kind_str().to_string();
    let kind_in = prompt_config_line(&format!(
        "kind [{}] (openai|anthropic|deepseek|openrouter|groq|gemini|mock): ",
        kind_default
    ))?;
    let kind_was_default = kind_in.trim().is_empty();
    let kind_raw = if kind_was_default {
        kind_default
    } else {
        kind_in.trim().to_ascii_lowercase()
    };
    let preset = config::provider_preset(&kind_raw);
    let kind: config::ProviderKind = if let Some(p) = preset {
        p.kind
    } else {
        kind_raw
            .parse()
            .map_err(|e: HarnessError| HarnessError::Config(e.to_string()))?
    };
    let explicit_preset = preset.filter(|p| {
        !kind_was_default && !matches!(p.name, "openai" | "anthropic" | "mock")
    });
    let kind_changed = kind != current.kind;
    let (hint_base, hint_model) = match preset {
        Some(p) => (p.base_url, p.model),
        None => {
            let (base, model, _) = config::provider_hints(kind);
            (base, model)
        }
    };

    let base_default = if explicit_preset.is_some() || kind_changed {
        hint_base.to_string()
    } else {
        current.base_url.clone()
    };
    let base_in = prompt_config_line(&format!("base_url [{}]: ", base_default))?;
    let base_url = if base_in.trim().is_empty() {
        base_default
    } else {
        base_in.trim().to_string()
    };

    let model_default = if explicit_preset.is_some() || kind_changed {
        hint_model.to_string()
    } else {
        current.model.clone()
    };
    let model_in = prompt_config_line(&format!("model [{}]: ", model_default))?;
    let model = if model_in.trim().is_empty() {
        model_default
    } else {
        model_in.trim().to_string()
    };

    let api_key_env = choose_api_key_env(kind, preset);
    let has_key = !std::env::var(&api_key_env)
        .unwrap_or_default()
        .trim()
        .is_empty()
        || config::env_file_var(&api_key_env).is_some();
    let key_prompt = if has_key {
        format!(
            "api_key [${} already set; leave blank to keep]: ",
            api_key_env
        )
    } else {
        format!(
            "api_key [saved as ${} in {}; mask input, paste ok; blank to skip]: ",
            api_key_env,
            config::env_file_path().display()
        )
    };
    let key_in = prompt_config_secret(&key_prompt)?;
    let key_trim = key_in.trim().to_string();
    if !key_trim.is_empty() {
        let env_path = config::write_env_file_var(&api_key_env, &key_trim)?;
        println!(
            "saved ${} to {} (mode 0600; loaded automatically on startup)",
            api_key_env,
            env_path.display()
        );
    }

    write_provider_config(&target, kind, &base_url, &model, &api_key_env)?;
    println!("wrote {}", target.display());
    println!(
        "[provider] kind={} base_url={} model={} api_key_env={}",
        kind.as_str(),
        base_url,
        model,
        api_key_env
    );
    if key_trim.is_empty() && !has_key && kind != config::ProviderKind::Mock {
        println!(
            "note: no API key set; export {} or re-run `cavesson config`",
            api_key_env
        );
    }

    let check = config::load(root, &CliOverrides::default());
    match check {
        Ok(l) => println!(
            "configuration OK: provider={} model={}",
            l.config.provider.kind_str(),
            l.config.provider.model
        ),
        Err(e) => eprintln!("warning: config written but validation failed: {}", e),
    }
    Ok(EXIT_OK)
}

fn main() -> std::process::ExitCode {
    // Load provider keys saved by `cavesson config` (existing env vars win).
    config::load_env_files();
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let code = match e.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => 0,
                _ => EXIT_USAGE,
            };
            let _ = e.print();
            return std::process::ExitCode::from(code as u8);
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("failed to start async runtime: {}", e);
            return std::process::ExitCode::from(EXIT_FATAL as u8);
        }
    };
    let code = rt.block_on(async_main(cli));
    std::process::ExitCode::from(code as u8)
}

/// Find `cavesson-tui` next to this executable, then on `PATH`.
fn find_tui_binary() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "cavesson-tui.exe"
    } else {
        "cavesson-tui"
    };
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
    {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

/// `cavesson tui [ARGS]` — hand over to the separate `cavesson-tui` binary.
fn launch_tui(args: Vec<String>) -> Result<i32> {
    let bin = find_tui_binary().ok_or_else(|| {
        HarnessError::Usage(
            "`cavesson-tui` was not found next to `cavesson` or on PATH; build it with \
             `cargo build --release --manifest-path tui/Cargo.toml` and copy \
             `tui/target/release/cavesson-tui` beside the `cavesson` binary"
                .into(),
        )
    })?;
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(&args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Replaces this process; only returns if the exec failed.
        let err = cmd.exec();
        Err(HarnessError::Fatal(format!(
            "cannot start {}: {}",
            bin.display(),
            err
        )))
    }
    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .map_err(|e| HarnessError::Fatal(format!("cannot start {}: {}", bin.display(), e)))?;
        Ok(status.code().unwrap_or(EXIT_FATAL))
    }
}

fn repo_root() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    Ok(std::fs::canonicalize(&cwd).unwrap_or(cwd))
}

fn store_path(root: &Path, cfg: &Config) -> PathBuf {
    let p = Path::new(&cfg.storage.db_path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

async fn async_main(cli: Cli) -> i32 {
    match run_cli(cli).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {}", e);
            e.exit_code()
        }
    }
}

async fn run_cli(cli: Cli) -> Result<i32> {
    let root = repo_root()?;
    match cli.command {
        Commands::Run {
            prompt,
            session,
            mode,
            max_turns,
            json,
            timeout,
            provider,
            model,
            base_url,
            approve_pending,
        } => {
            let overrides = CliOverrides {
                mode,
                provider,
                model,
                base_url,
                timeout_ms: timeout,
                max_turns,
            };
            let loaded = config::load(&root, &overrides)?;
            let cfg = loaded.config;
            init_observability(&root, &cfg);
            let approver = pick_approver(cfg.mode, approve_pending, json);
            let cancel = CancellationToken::new();
            spawn_signal_handler(cancel.clone(), cfg.timeouts.cancel_grace_ms, true);
            let agent = Agent::build(&root, cfg, approver, cancel, Ui::terminal(json)).await?;
            let outcome = agent
                .run(RunOptions {
                    session_id: session,
                    prompt,
                    resume: false,
                    approve_pending,
                    max_turns,
                })
                .await?;
            print_outcome(&outcome, json);
            Ok(outcome.exit_code)
        }
        Commands::Chat {
            session,
            continue_last,
            mode,
            max_turns,
            json,
            timeout,
            provider,
            model,
            base_url,
            approve_pending,
        } => {
            let opts = cavesson::chat::ChatOptions {
                session,
                continue_last,
                json,
                max_turns,
                approve_pending,
                mode,
                provider,
                model,
                base_url,
                timeout,
            };
            cavesson::chat::run(root, opts).await
        }
        Commands::Tui { args } => launch_tui(args),
        Commands::Resume {
            session_id,
            approve_pending,
            json,
            max_turns,
            timeout,
        } => {
            let overrides = CliOverrides {
                max_turns,
                timeout_ms: timeout,
                ..Default::default()
            };
            let loaded = config::load(&root, &overrides)?;
            let cfg = loaded.config;
            init_observability(&root, &cfg);
            let approver = pick_approver(cfg.mode, approve_pending, json);
            let cancel = CancellationToken::new();
            spawn_signal_handler(cancel.clone(), cfg.timeouts.cancel_grace_ms, true);
            let agent = Agent::build(&root, cfg, approver, cancel, Ui::terminal(json)).await?;
            let outcome = agent
                .run(RunOptions {
                    session_id: Some(session_id),
                    prompt: String::new(),
                    resume: true,
                    approve_pending,
                    max_turns,
                })
                .await?;
            print_outcome(&outcome, json);
            Ok(outcome.exit_code)
        }
        Commands::Replay {
            session_id,
            mode,
            verify_hash,
            json,
        } => {
            let mode = match mode.to_ascii_lowercase().as_str() {
                "mock" => ReplayMode::Mock,
                "live" => ReplayMode::Live,
                other => {
                    return Err(HarnessError::Usage(format!(
                        "invalid replay mode '{}' (expected mock|live)",
                        other
                    )))
                }
            };
            let loaded = config::load(&root, &CliOverrides::default())?;
            let cfg = loaded.config;
            let store = Store::open(&store_path(&root, &cfg))?;
            let redactor = Arc::new(SecretRedactor::new());
            let report = match mode {
                ReplayMode::Mock => replay::replay_mock(&store, &session_id, verify_hash)?,
                ReplayMode::Live => {
                    eprintln!(
                        "WARNING: live replay re-calls the configured LLM provider and may cause network side effects; results are diffed against the recorded trace."
                    );
                    let router = cavesson::agent::build_router(&cfg);
                    let cancel = CancellationToken::new();
                    spawn_signal_handler(cancel.clone(), cfg.timeouts.cancel_grace_ms, false);
                    replay::replay_live(&store, &session_id, router, &redactor, &cancel).await?
                }
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{}", report.summary());
                for t in &report.turns {
                    println!("── turn {} (t={}) ──", t.turn, t.logical_time);
                    if !t.assistant_text.is_empty() {
                        println!("  assistant: {}", t.assistant_text);
                    }
                    for tc in &t.tool_calls {
                        println!(
                            "  tool {} {} [{}] args={}",
                            tc.tool_call_id, tc.tool_name, tc.status, tc.arguments
                        );
                        if let Some(h) = &tc.output_sha256 {
                            let check = report
                                .hash_checks
                                .iter()
                                .find(|c| c.tool_call_id == tc.tool_call_id);
                            match check {
                                Some(c) if c.matched => {
                                    println!("    sha256:{} MATCH ✓", &h[..12.min(h.len())])
                                }
                                Some(c) => println!(
                                    "    sha256 expected {} actual {} MISMATCH ✗",
                                    c.expected, c.actual
                                ),
                                None => {}
                            }
                        }
                    }
                }
                for d in &report.diffs {
                    println!("DIFF: {}", d);
                }
                println!(
                    "[{}] {}",
                    if report.verified {
                        "verified"
                    } else {
                        "hash-mismatch"
                    },
                    report.summary()
                );
            }
            Ok(report.exit_code)
        }
        Commands::Sessions { command } => {
            let loaded = config::load(&root, &CliOverrides::default())?;
            let cfg = loaded.config;
            let store = Store::open(&store_path(&root, &cfg))?;
            match command {
                SessionsCmd::List { json } => {
                    let sessions = store.list_sessions()?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&sessions)?);
                    } else if sessions.is_empty() {
                        println!(
                            "no sessions recorded in {}",
                            store_path(&root, &cfg).display()
                        );
                    } else {
                        println!(
                            "{:<20} {:<10} {:>5} {:>10} {:>10} {:<25} PROMPT",
                            "SESSION", "STATUS", "TURN", "IN_TOK", "OUT_TOK", "UPDATED"
                        );
                        for s in sessions {
                            println!(
                                "{:<20} {:<10} {:>5} {:>10} {:>10} {:<25} {}",
                                s.session_id,
                                s.status,
                                s.turn,
                                s.input_tokens,
                                s.output_tokens,
                                s.updated_at.chars().take(25).collect::<String>(),
                                s.prompt.chars().take(60).collect::<String>()
                            );
                        }
                    }
                    Ok(EXIT_OK)
                }
                SessionsCmd::Inspect { session_id, json } => {
                    let s = store.get_session(&session_id)?.ok_or_else(|| {
                        HarnessError::Usage(format!("session '{}' not found", session_id))
                    })?;
                    let events = store.list_events(&session_id)?;
                    let checkpoints = store.list_checkpoints(&session_id)?;
                    let tool_calls = store.list_tool_calls(&session_id)?;
                    let traces = store.list_llm_traces(&session_id)?;
                    let doc = json!({
                        "session": s,
                        "events": events,
                        "checkpoints": checkpoints,
                        "tool_calls": tool_calls,
                        "llm_traces": traces,
                    });
                    if json {
                        println!("{}", serde_json::to_string_pretty(&doc)?);
                    } else {
                        println!(
                            "session   {}  status={}  mode={}  turn={}/{}",
                            s.session_id, s.status, s.mode, s.turn, s.max_turns
                        );
                        println!("repo_hash {}  root={}", s.repo_hash, s.repo_root);
                        println!("prompt    {}", s.prompt);
                        println!(
                            "tokens    in={} out={} cost=${:.4} provider={:?} model={:?}",
                            s.input_tokens, s.output_tokens, s.cost_usd, s.provider, s.model
                        );
                        println!(
                            "final     {}",
                            s.final_answer.clone().unwrap_or_else(|| "-".into())
                        );
                        println!("\ncheckpoints ({}):", checkpoints.len());
                        for c in &checkpoints {
                            println!(
                                "  #{} turn={:?} seq={} state={} hash={}",
                                c.id, c.turn_id, c.last_event_seq, c.state_name, c.state_hash
                            );
                        }
                        println!("\ntool_calls ({}):", tool_calls.len());
                        for t in &tool_calls {
                            println!(
                                "  {} {} [{}] hash={}",
                                t.tool_call_id,
                                t.tool_name,
                                t.status,
                                t.output_hash.clone().unwrap_or_else(|| "-".into())
                            );
                        }
                        println!("\nevents ({}):", events.len());
                        for e in &events {
                            println!(
                                "  #{:<4} {:<28} tool={:<10} status={}",
                                e.seq_id,
                                e.event_type,
                                e.tool_call_id.clone().unwrap_or_else(|| "-".into()),
                                e.status.clone().unwrap_or_default()
                            );
                        }
                        println!("\nllm_traces ({}):", traces.len());
                        for t in &traces {
                            println!("  #{} turn={} ttft_provider={:?}ms ttft_local={:?}ms in={:?} out={:?}", t.id, t.turn_id, t.ttft_provider_ms, t.ttft_local_overhead_ms, t.input_tokens, t.output_tokens);
                        }
                    }
                    Ok(EXIT_OK)
                }
                SessionsCmd::Prune { older_than, json } => {
                    let dur = parse_duration(&older_than)?;
                    let cutoff = chrono::Utc::now()
                        - chrono::Duration::from_std(dur)
                            .unwrap_or_else(|_| chrono::Duration::days(30));
                    let cutoff_iso = cutoff.to_rfc3339();
                    let removed = store.prune_sessions(&cutoff_iso)?;
                    let expired_mem = store.prune_expired_memory()?;
                    // Also enforce log retention.
                    let log_dir = log_dir(&root, &cfg);
                    let logs_removed = observe::enforce_log_retention(
                        &log_dir,
                        cfg.observability.log_retention_days,
                    );
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "cutoff": cutoff_iso,
                                "sessions_removed": removed,
                                "memory_entries_expired": expired_mem,
                                "log_files_removed": logs_removed,
                            }))?
                        );
                    } else {
                        println!(
                            "pruned {} session(s) older than {} (cutoff {}); {} expired memory entries, {} old log files removed",
                            removed.len(),
                            older_than,
                            cutoff_iso,
                            expired_mem,
                            logs_removed
                        );
                        for id in &removed {
                            println!("  removed {}", id);
                        }
                    }
                    Ok(EXIT_OK)
                }
            }
        }
        Commands::Config {
            repo: config_repo,
            global: config_global,
            command,
        } => match command {
            None => run_config_wizard(&root, config_repo, config_global),
            Some(ConfigCmd::Init { force, repo }) => {
                let path = if repo {
                    config::repo_config_path(&root)
                } else {
                    config::global_config_path()
                };
                if path.exists() && !force {
                    return Err(HarnessError::Config(format!(
                        "{} already exists (use --force to overwrite)",
                        path.display()
                    )));
                }
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, config::DEFAULT_CONFIG_TEMPLATE)?;
                println!("wrote {}", path.display());
                Ok(EXIT_OK)
            }
            Some(ConfigCmd::Validate) => {
                let loaded = config::load(&root, &CliOverrides::default())?;
                println!(
                    "configuration OK: mode={} provider={} model={} max_turns={} db={}",
                    loaded.config.mode,
                    loaded.config.provider.kind_str(),
                    loaded.config.provider.model,
                    loaded.config.max_turns,
                    loaded.config.storage.db_path
                );
                println!(
                    "sources: repo={} ({}) global={} ({})",
                    loaded.repo_config_path.display(),
                    if loaded.repo_config_present {
                        "present"
                    } else {
                        "absent"
                    },
                    loaded.global_config_path.display(),
                    if loaded.global_config_present {
                        "present"
                    } else {
                        "absent"
                    },
                );
                Ok(EXIT_OK)
            }
            Some(ConfigCmd::Show { json: _ }) => {
                let loaded = config::load(&root, &CliOverrides::default())?;
                let redactor = SecretRedactor::new();
                let v = serde_json::to_value(&loaded.config)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&redactor.redact_json(&v))?
                );
                Ok(EXIT_OK)
            }
        },
        Commands::Mcp { command } => {
            let loaded = config::load(&root, &CliOverrides::default())?;
            let cfg = loaded.config;
            match command {
                McpCmd::List => {
                    if cfg.mcp.servers.is_empty() {
                        println!("no MCP servers configured (allowlist is empty)");
                    } else {
                        for s in &cfg.mcp.servers {
                            println!(
                                "{:<20} {:<6} {:<30} timeout={}ms args={:?} env_allowlist={:?}",
                                s.name,
                                s.transport,
                                s.command,
                                s.timeout_ms,
                                s.args,
                                s.env_allowlist
                            );
                        }
                    }
                    Ok(EXIT_OK)
                }
                McpCmd::Add {
                    name,
                    command,
                    args,
                    timeout_ms,
                } => {
                    let path =
                        mcp::add_server_to_config(&root, &name, &command, &args, timeout_ms)?;
                    println!(
                        "added MCP server '{}' to allowlist ({})",
                        name,
                        path.display()
                    );
                    Ok(EXIT_OK)
                }
                McpCmd::Remove { name } => {
                    let removed = mcp::remove_server_from_config(&root, &name)?;
                    if removed {
                        println!("removed MCP server '{}' from allowlist", name);
                        Ok(EXIT_OK)
                    } else {
                        Err(HarnessError::Usage(format!(
                            "MCP server '{}' not found in config",
                            name
                        )))
                    }
                }
                McpCmd::Test { name } => {
                    let srv = cfg
                        .mcp
                        .servers
                        .iter()
                        .find(|s| s.name == name)
                        .ok_or_else(|| HarnessError::security("MCP_NOT_ALLOWLISTED", format!("MCP server '{}' is not in the allowlist; add it with `cavesson mcp add`", name)))?
                        .clone();
                    let redactor = Arc::new(SecretRedactor::new());
                    let mut client = mcp::McpClient::connect(&srv, redactor).await?;
                    let tools = client.list_tools().await?;
                    println!("✓ {} (stdio) healthy · {} tools", name, tools.len());
                    for t in &tools {
                        println!(
                            "  - {} {}",
                            t.name,
                            t.description.chars().take(80).collect::<String>()
                        );
                    }
                    client.shutdown().await;
                    Ok(EXIT_OK)
                }
            }
        }
    }
}

fn init_observability(root: &Path, cfg: &Config) {
    let redactor = Arc::new(SecretRedactor::new());
    let dir = log_dir(root, cfg);
    let _ = std::fs::create_dir_all(&dir);
    let _ = observe::enforce_log_retention(&dir, cfg.observability.log_retention_days);
    observe::init_tracing(&cfg.observability.log_level, Some(&dir), false, redactor);
}

fn log_dir(root: &Path, cfg: &Config) -> PathBuf {
    match &cfg.observability.log_dir {
        Some(d) if Path::new(d).is_absolute() => PathBuf::from(d),
        Some(d) => root.join(d),
        None => root.join(".agent").join("logs"),
    }
}

fn pick_approver(mode: ApprovalMode, approve_pending: bool, json: bool) -> Arc<dyn Approver> {
    if mode == ApprovalMode::Yolo || approve_pending {
        return Arc::new(AutoApprover);
    }
    if !json && std::io::stdin().is_terminal() {
        Arc::new(InteractiveApprover)
    } else {
        eprintln!(
            "note: non-interactive run — tools requiring confirmation will be denied. Re-run with --approve-pending to auto-approve, or use --mode trusted/yolo."
        );
        Arc::new(DenyApprover {
            reason: "non-interactive".into(),
        })
    }
}

fn print_outcome(outcome: &RunOutcome, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "event": "run.finished",
                "session_id": outcome.session_id,
                "status": outcome.status,
                "exit_code": outcome.exit_code,
                "turn": outcome.turn,
                "final_answer": outcome.final_answer,
                "error": outcome.error,
            }))
            .unwrap_or_default()
        );
    } else if let Some(err) = &outcome.error {
        eprintln!(
            "session {} ended: {} ({})",
            outcome.session_id, outcome.status, err
        );
    }
}

/// Listen for SIGINT/SIGTERM, trigger the cancellation token and enforce a hard
/// grace-period watchdog (PRD §10.2).
fn spawn_signal_handler(cancel: CancellationToken, grace_ms: u64, force_exit: bool) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut term = match signal(SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => return,
            };
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        eprintln!(
            "\n^C received — cancelling gracefully (grace {} ms)",
            grace_ms
        );
        cancel.cancel();
        if force_exit {
            tokio::time::sleep(std::time::Duration::from_millis(grace_ms + 500)).await;
            eprintln!("grace period elapsed; exiting with code {}", EXIT_CANCELLED);
            std::process::exit(EXIT_CANCELLED);
        }
    });
}

fn parse_duration(s: &str) -> Result<std::time::Duration> {
    let t = s.trim();
    if t.is_empty() {
        return Err(HarnessError::Usage("empty duration".into()));
    }
    let (num, unit) = t.split_at(t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len()));
    let n: u64 = num
        .parse()
        .map_err(|_| HarnessError::Usage(format!("invalid duration '{}'", s)))?;
    let secs = match unit {
        "s" | "" => n,
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86400,
        "w" => n * 7 * 86400,
        other => {
            return Err(HarnessError::Usage(format!(
                "invalid duration unit '{}' (use s|m|h|d|w)",
                other
            )))
        }
    };
    Ok(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("30d").unwrap().as_secs(), 30 * 86400);
        assert_eq!(parse_duration("12h").unwrap().as_secs(), 12 * 3600);
        assert!(parse_duration("abc").is_err());
        assert!(parse_duration("5x").is_err());
    }
}
