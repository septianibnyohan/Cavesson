//! `cavesson replay` command.
use cavesson::config::{self, CliOverrides};
use cavesson::error::HarnessError;
use cavesson::replay::ReplayMode;
use cavesson::security::SecretRedactor;
use cavesson::store::Store;
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use super::*;

/// `cavesson replay <session_id>` — replay a completed session (mock|live).
pub(crate) async fn cmd_replay(
    root: &Path,
    session_id: String,
    mode: String,
    verify_hash: bool,
    json: bool,
) -> cavesson::error::Result<i32> {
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
    let loaded = config::load(root, &CliOverrides::default())?;
    let cfg = loaded.config;
    let store = Store::open(&store_path(root, &cfg))?;
    let redactor = Arc::new(SecretRedactor::new());
    let report = match mode {
        ReplayMode::Mock => cavesson::replay::replay_mock(&store, &session_id, verify_hash)?,
        ReplayMode::Live => {
            eprintln!(
                "WARNING: live replay re-calls the configured LLM provider and may cause network side effects; results are diffed against the recorded trace."
            );
            let router = cavesson::agent::build_router(&cfg);
            let cancel = CancellationToken::new();
            spawn_signal_handler(cancel.clone(), cfg.timeouts.cancel_grace_ms, false);
            cavesson::replay::replay_live(&store, &session_id, router, &redactor, &cancel).await?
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
