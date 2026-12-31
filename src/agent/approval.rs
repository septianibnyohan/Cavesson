//! Approval requests, [`Approver`] trait and built-in implementations.

use crate::tools::BoxFuture;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Approvals
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub tool: String,
    pub tool_call_id: String,
    pub mode: String,
    pub summary: String,
    pub ambiguous_after_crash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ApprovalDecision {
    Approved,
    Denied,
}

pub trait Approver: Send + Sync {
    fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision>;
}

/// Approves everything (yolo mode, `--approve-pending`, tests).
pub struct AutoApprover;
impl Approver for AutoApprover {
    fn approve<'a>(&'a self, _req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async { ApprovalDecision::Approved })
    }
}

/// Denies everything (non-interactive runs without `--approve-pending`).
pub struct DenyApprover {
    pub reason: String,
}
impl Approver for DenyApprover {
    fn approve<'a>(&'a self, _req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async { ApprovalDecision::Denied })
    }
}

/// Interactive y/N prompt on stdin.
pub struct InteractiveApprover;
impl Approver for InteractiveApprover {
    fn approve<'a>(&'a self, req: &'a ApprovalRequest) -> BoxFuture<'a, ApprovalDecision> {
        Box::pin(async move {
            let prompt = format!(
                "[?] Approve {}? (mode: {})\n    {}\n    type y to approve, anything else to deny: ",
                req.tool, req.mode, req.summary
            );
            tokio::task::spawn_blocking(move || {
                use std::io::{IsTerminal, Write};
                print!("{}", prompt);
                let _ = std::io::stdout().flush();
                if !std::io::stdin().is_terminal() {
                    return ApprovalDecision::Denied;
                }
                let mut line = String::new();
                if std::io::stdin().read_line(&mut line).is_err() {
                    return ApprovalDecision::Denied;
                }
                let ans = line.trim().to_ascii_lowercase();
                if ans == "y" || ans == "yes" {
                    ApprovalDecision::Approved
                } else {
                    ApprovalDecision::Denied
                }
            })
            .await
            .unwrap_or(ApprovalDecision::Denied)
        })
    }
}
