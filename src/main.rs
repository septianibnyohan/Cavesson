//! `cavesson` — Cavesson AI agent harness CLI (PRD §3).
//!
//! Thin entry point: parse args, boot the tokio runtime and dispatch each
//! subcommand to its handler in [`cli`].

mod cli;

use cavesson::config;
use cavesson::error::{EXIT_FATAL, EXIT_USAGE};
use clap::Parser;

use crate::cli::{Cli, Commands};

async fn async_main(cli: Cli) -> i32 {
    match run_cli(cli).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {}", e);
            e.exit_code()
        }
    }
}

async fn run_cli(cli: Cli) -> cavesson::error::Result<i32> {
    let root = cli::repo_root()?;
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
            cli::cmd_run(
                &root,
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
            )
            .await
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
            cli::cmd_chat(
                root,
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
            )
            .await
        }
        Commands::Tui { args } => cli::launch_tui(args),
        Commands::Resume {
            session_id,
            approve_pending,
            json,
            max_turns,
            timeout,
        } => {
            cli::cmd_resume(&root, session_id, approve_pending, json, max_turns, timeout).await
        }
        Commands::Replay {
            session_id,
            mode,
            verify_hash,
            json,
        } => cli::cmd_replay(&root, session_id, mode, verify_hash, json).await,
        Commands::Sessions { command } => cli::cmd_sessions(&root, command).await,
        Commands::Config {
            repo: config_repo,
            global: config_global,
            command,
        } => match command {
            None => cli::run_config_wizard(&root, config_repo, config_global),
            Some(cmd) => cli::cmd_config(&root, config_repo, config_global, Some(cmd)).await,
        },
        Commands::Mcp { command } => cli::cmd_mcp(&root, command).await,
    }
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

