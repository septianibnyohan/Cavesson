//! `cavesson run` and `cavesson resume` commands.
use cavesson::agent::{Agent, RunOptions, Ui};
use cavesson::config::{self, CliOverrides};
use cavesson::observe;
use std::path::Path;
use tokio_util::sync::CancellationToken;

use super::*;

/// `cavesson run --prompt ...` — start a new agent session.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn cmd_run(
    root: &Path,
    prompt: String,
    session: Option<String>,
    mode: Option<String>,
    max_turns: Option<u32>,
    json: bool,
    timeout: Option<u64>,
    provider: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    approve_pending: bool,
) -> cavesson::error::Result<i32> {
    let overrides = CliOverrides {
        mode,
        provider,
        model,
        base_url,
        timeout_ms: timeout,
        max_turns,
    };
    let loaded = config::load(root, &overrides)?;
    let cfg = loaded.config;
    observe::init(root, &cfg);
    let approver = pick_approver(cfg.mode, approve_pending, json);
    let cancel = CancellationToken::new();
    spawn_signal_handler(cancel.clone(), cfg.timeouts.cancel_grace_ms, true);
    let agent = Agent::build(root, cfg, approver, cancel, Ui::terminal(json)).await?;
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
/// `cavesson resume <session_id>` — resume from the latest checkpoint.
pub(crate) async fn cmd_resume(
    root: &Path,
    session_id: String,
    approve_pending: bool,
    json: bool,
    max_turns: Option<u32>,
    timeout: Option<u64>,
) -> cavesson::error::Result<i32> {
    let overrides = CliOverrides {
        max_turns,
        timeout_ms: timeout,
        ..Default::default()
    };
    let loaded = config::load(root, &overrides)?;
    let cfg = loaded.config;
    observe::init(root, &cfg);
    let approver = pick_approver(cfg.mode, approve_pending, json);
    let cancel = CancellationToken::new();
    spawn_signal_handler(cancel.clone(), cfg.timeouts.cancel_grace_ms, true);
    let agent = Agent::build(root, cfg, approver, cancel, Ui::terminal(json)).await?;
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
