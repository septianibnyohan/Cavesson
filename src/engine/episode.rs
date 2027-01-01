//! [`run_episode`] — the *only* episode path shared by every front-end. The
//! line REPL prints the CLI footer (or JSONL events) around it; [`super::Engine`]
//! adds its own event stream for TUI/GUI instead. Keeping one implementation is
//! what stops `cavesson chat`, `cavesson tui` and the GUI from drifting apart.

use crate::agent::Agent;
use crate::agent::status::StatusState;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::commands::ChatOptions;


/// Run one user prompt as a single episode of an already-open session. This is
/// the *only* episode implementation shared by every front-end; `Engine` adds
/// its own event stream around it for TUI/GUI, while the line REPL prints the
/// standard CLI footer (or the `chat.episode_finished` / `chat.episode_failed`
/// JSONL events in JSON mode).
pub async fn run_episode(
    agent: &Agent,
    session_id: &str,
    prompt: &str,
    opts: &ChatOptions,
    active: &Arc<AtomicBool>,
    show_footer: bool,
) {
    let before_turn = agent
        .store
        .get_session(session_id)
        .ok()
        .flatten()
        .map(|s| s.turn)
        .unwrap_or(0);

    agent.cancel.reset();
    active.store(true, Ordering::SeqCst);
    let result = agent
        .continue_episode(session_id, prompt, opts.max_turns, opts.approve_pending)
        .await;
    active.store(false, Ordering::SeqCst);

    match result {
        Ok(outcome) => {
            let after_turn = agent
                .store
                .get_session(session_id)
                .ok()
                .flatten()
                .map(|s| s.turn)
                .unwrap_or(before_turn);
            let turns = after_turn.saturating_sub(before_turn);
            if agent.ui.json {
                println!(
                    "{}",
                    json!({
                        "event": "chat.episode_finished",
                        "session_id": outcome.session_id,
                        "status": outcome.status,
                        "exit_code": outcome.exit_code,
                        "turns": turns,
                        "turn": outcome.turn,
                    })
                );
            } else if show_footer {
                let usage = agent.router.usage();
                let ok = outcome.status == "completed";
                let status = if ok {
                    agent.ui.paint("1;32", "✓ Done")
                } else {
                    agent.ui.paint(
                        "1;31",
                        &format!("✗ {} (exit {})", outcome.status, outcome.exit_code),
                    )
                };
                let details = format!(
                    "{} turn(s) · {} in / {} out tokens · ${:.4} · {}",
                    turns,
                    usage.input_tokens,
                    usage.output_tokens,
                    usage.cost_usd,
                    outcome.session_id
                );
                println!("\n{}  {}\n", status, agent.ui.paint("2", &details));
            }
        }
        Err(e) => {
            let _ = agent
                .store
                .update_session_status(session_id, "awaiting_input");
            // OSC 7501: the episode stopped with an error (loop_.rs reports
            // the completed/cancelled/done/idle cases itself).
            agent.status.report(
                StatusState::Error,
                None,
                crate::agent::status::APP_NAME,
                None,
                Some(&e.to_string()),
            );
            eprintln!("error: {}", e);
            if agent.ui.json {
                println!(
                    "{}",
                    json!({
                        "event": "chat.episode_failed",
                        "session_id": session_id,
                        "error": e.to_string(),
                    })
                );
            }
        }
    }
}
