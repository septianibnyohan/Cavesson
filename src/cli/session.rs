//! `cavesson sessions list|inspect|prune` commands.
use cavesson::config::{self, CliOverrides};
use cavesson::error::{HarnessError, EXIT_OK};
use cavesson::observe;
use cavesson::store::Store;
use std::path::Path;

use serde_json::json;

use super::*;

/// `cavesson sessions ...` — inspect or prune stored sessions.
pub(crate) async fn cmd_sessions(
    root: &Path,
    command: SessionsCmd,
) -> cavesson::error::Result<i32> {
    let loaded = config::load(root, &CliOverrides::default())?;
    let cfg = loaded.config;
    let store = Store::open(&store_path(root, &cfg))?;
    match command {
        SessionsCmd::List { json } => {
            let sessions = store.list_sessions()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&sessions)?);
            } else if sessions.is_empty() {
                println!(
                    "no sessions recorded in {}",
                    store_path(root, &cfg).display()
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
                    println!(
                        "  #{} turn={} ttft_provider={:?}ms ttft_local={:?}ms in={:?} out={:?}",
                        t.id,
                        t.turn_id,
                        t.ttft_provider_ms,
                        t.ttft_local_overhead_ms,
                        t.input_tokens,
                        t.output_tokens
                    );
                }
            }
            Ok(EXIT_OK)
        }
        SessionsCmd::Prune { older_than, json } => {
            let dur = parse_duration(&older_than)?;
            let cutoff = chrono::Utc::now()
                - chrono::Duration::from_std(dur).unwrap_or_else(|_| chrono::Duration::days(30));
            let cutoff_iso = cutoff.to_rfc3339();
            let removed = store.prune_sessions(&cutoff_iso)?;
            let expired_mem = store.prune_expired_memory()?;
            // Also enforce log retention.
            let log_dir = observe::log_dir(root, &cfg);
            let logs_removed =
                observe::enforce_log_retention(&log_dir, cfg.observability.log_retention_days);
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
