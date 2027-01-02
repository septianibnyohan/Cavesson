//! Shared CLI helpers: approver selection, outcome printing, signals, durations.
use cavesson::agent::{Approver, AutoApprover, DenyApprover, InteractiveApprover, RunOutcome};
use cavesson::error::{HarnessError, EXIT_CANCELLED};
use cavesson::security::ApprovalMode;
use serde_json::json;
use std::io::IsTerminal;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub(crate) fn pick_approver(
    mode: ApprovalMode,
    approve_pending: bool,
    json: bool,
) -> Arc<dyn Approver> {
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

pub(crate) fn print_outcome(outcome: &RunOutcome, json: bool) {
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
pub(crate) fn spawn_signal_handler(cancel: CancellationToken, grace_ms: u64, force_exit: bool) {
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

pub(crate) fn parse_duration(s: &str) -> cavesson::error::Result<std::time::Duration> {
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
