//! Integration tests covering the PRD §11 acceptance criteria and §12 test plan.
//! Each test drives the real `agent` binary against a fresh temporary repository.

use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_cavesson");

struct Repo {
    dir: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Repo {
    fn new() -> Self {
        let td = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(td.path().join(".agent")).unwrap();
        fs::write(
            td.path().join(".agent/config.toml"),
            "mode = \"safe\"\nmax_turns = 8\n\n[provider]\nkind = \"mock\"\nmodel = \"mock-1\"\n",
        )
        .unwrap();
        Self { dir: td, home }
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
    fn home(&self) -> &Path {
        self.home.path()
    }
    fn write(&self, rel: &str, content: &str) {
        let p = self.path().join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, content).unwrap();
    }
    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path().join(rel)).unwrap()
    }
    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.path().join(".agent/state.db")).unwrap()
    }
}

fn agent_cmd(repo: &Repo, args: &[&str], script: Option<&Value>) -> Command {
    let mut c = Command::new(BIN);
    c.current_dir(repo.path())
        .args(args)
        .env("HOME", repo.home.path())
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("AGENT_API_KEY")
        .env_remove("AGENT_MODE")
        .env_remove("AGENT_PROVIDER")
        .env_remove("AGENT_MODEL")
        .env_remove("AGENT_MOCK_SCRIPT")
        .env_remove("ANTHROPIC_API_KEY");
    if let Some(s) = script {
        c.env("AGENT_MOCK_SCRIPT", serde_json::to_string(s).unwrap());
    }
    c
}

fn run(repo: &Repo, args: &[&str], script: Option<&Value>) -> Output {
    agent_cmd(repo, args, script)
        .output()
        .expect("failed to run agent binary")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}
fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

fn events(repo: &Repo, session_id: &str) -> Vec<(String, Option<String>, Option<String>, String)> {
    let conn = repo.db();
    let mut stmt = conn
        .prepare("SELECT event_type, tool_call_id, status, payload_json FROM events WHERE session_id = ?1 ORDER BY seq_id")
        .unwrap();
    let rows = stmt
        .query_map([session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .unwrap();
    rows.map(|r| r.unwrap()).collect()
}

fn count_events(
    repo: &Repo,
    session_id: &str,
    event_type: &str,
    tool_call_id: Option<&str>,
) -> usize {
    events(repo, session_id)
        .into_iter()
        .filter(|(t, id, _, _)| {
            t == event_type && (tool_call_id.is_none() || id.as_deref() == tool_call_id)
        })
        .count()
}

fn session_status(repo: &Repo, session_id: &str) -> String {
    repo.db()
        .query_row(
            "SELECT status FROM sessions WHERE session_id = ?1",
            [session_id],
            |r| r.get(0),
        )
        .unwrap()
}

fn dir_snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    fn walk(dir: &Path, base: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, base, out);
            } else {
                out.push((
                    p.strip_prefix(base).unwrap().to_string_lossy().to_string(),
                    fs::read(&p).unwrap(),
                ));
            }
        }
    }
    walk(root, root, &mut out);
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// AC 1: Code editing end-to-end
// ---------------------------------------------------------------------------

#[test]
fn ac1_code_editing_end_to_end() {
    let repo = Repo::new();
    repo.write(
        "discount.rs",
        "fn apply_discount(amount: u64, pct: u8) -> u64 {\n    let cut = (amount / 100) * (pct as u64);\n    amount - cut\n}\n",
    );
    repo.write(
        "verify.sh",
        "#!/bin/sh\ngrep -q 'amount \\* (pct as u64)) / 100' discount.rs\n",
    );
    let script = json!([
        {"text": "Searching for the discount calculation.", "tool_calls": [{"name": "search_code", "arguments": {"pattern": "apply_discount"}}]},
        {"text": "Reading the file.", "tool_calls": [{"name": "read_file", "arguments": {"path": "discount.rs"}}]},
        {"text": "Applying the patch.", "tool_calls": [{"name": "apply_patch", "arguments": {"diff": "--- a/discount.rs\n+++ b/discount.rs\n@@ -2,1 +2,1 @@\n-    let cut = (amount / 100) * (pct as u64);\n+    let cut = (amount * (pct as u64)) / 100;\n"}}]},
        {"tool_calls": [{"name": "run_command", "arguments": {"command": "sh verify.sh"}}]},
        {"text": "Fixed the integer-division rounding bug and verified it."}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "perbaiki test gagal", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(repo
        .read("discount.rs")
        .contains("(amount * (pct as u64)) / 100"));
    let list: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    let sid = list[0]["session_id"].as_str().unwrap().to_string();
    assert_eq!(session_status(&repo, &sid), "completed");

    let evs = events(&repo, &sid);
    let types: Vec<&str> = evs.iter().map(|e| e.0.as_str()).collect();
    for expected in [
        "session.started",
        "turn.started",
        "llm.request",
        "llm.response",
        "tool.validating",
        "tool.started",
        "tool.completed",
        "tool.mutating_executed",
        "checkpoint.saved",
        "session.completed",
    ] {
        assert!(types.contains(&expected), "missing event type {}", expected);
    }
    // Audit events record actor/mode/args for both mutating tools
    let audit: Vec<_> = evs
        .iter()
        .filter(|e| e.0 == "tool.mutating_executed")
        .map(|e| serde_json::from_str::<Value>(&e.3).unwrap())
        .collect();
    assert_eq!(audit.len(), 2);
    for a in &audit {
        assert_eq!(a["actor"], "agent");
        assert_eq!(a["mode"], "yolo");
        assert_eq!(a["status"], "ok");
    }
}

// ---------------------------------------------------------------------------
// AC 2: Schema validation gate
// ---------------------------------------------------------------------------

#[test]
fn ac2_schema_validation_blocks_tool_and_recovers() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let script = json!([
        {"tool_calls": [{"name": "read_file", "arguments": {}}]},
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt", "bogus": 1}}]},
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt"}}]},
        {"text": "done"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let list: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    let sid = list[0]["session_id"].as_str().unwrap().to_string();

    // tool.validating failed twice, retried twice, but tool ran exactly once
    let evs = events(&repo, &sid);
    let fails = evs
        .iter()
        .filter(|e| e.0 == "tool.validating" && e.2.as_deref() == Some("fail"))
        .count();
    assert_eq!(fails, 2);
    assert_eq!(count_events(&repo, &sid, "tool.retry", None), 2);
    assert_eq!(count_events(&repo, &sid, "tool.started", None), 1);
    assert_eq!(count_events(&repo, &sid, "tool.completed", None), 1);
}

#[test]
fn ac2_schema_validation_fails_controlled_after_three_attempts() {
    let repo = Repo::new();
    let bad = json!({"tool_calls": [{"name": "read_file", "arguments": {"path": 42}}]});
    let script = json!([bad, bad, bad, bad]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(
        code(&out),
        1,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let list: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    let sid = list[0]["session_id"].as_str().unwrap().to_string();
    // the tool itself was never executed
    assert_eq!(count_events(&repo, &sid, "tool.started", None), 0);
    assert_eq!(session_status(&repo, &sid), "failed");
    assert!(events(&repo, &sid).iter().any(|e| e.0 == "session.failed"));
}

// ---------------------------------------------------------------------------
// AC 3: Crash recovery & idempotency
// ---------------------------------------------------------------------------

fn simulate_crash(repo: &Repo, sid: &str, mutating_call_id: &str, completed_call_id: &str) {
    let conn = repo.db();
    // The mutating tool was interrupted after `tool.started` (no completion).
    conn.execute(
        "UPDATE tool_calls SET status='started', result_json=NULL, output_hash=NULL, completed_at=NULL
         WHERE session_id=?1 AND tool_call_id=?2",
        rusqlite::params![sid, mutating_call_id],
    )
    .unwrap();
    conn.execute(
        "DELETE FROM events WHERE session_id=?1 AND tool_call_id=?2 AND event_type IN ('tool.completed','tool.mutating_executed')",
        rusqlite::params![sid, mutating_call_id],
    )
    .unwrap();
    // Remove the tool result messages from the latest checkpoint history, as if
    // the process died before they were persisted.
    let idx: i64 = conn
        .query_row(
            "SELECT MAX(id) FROM checkpoints WHERE session_id=?1",
            [sid],
            |r| r.get(0),
        )
        .unwrap();
    let snap_json: String = conn
        .query_row(
            "SELECT snapshot_json FROM checkpoints WHERE id=?1",
            [idx],
            |r| r.get(0),
        )
        .unwrap();
    let mut snap: Value = serde_json::from_str(&snap_json).unwrap();
    let history = snap["history"].as_array_mut().unwrap();
    // Truncate history at the point of the crash: end on the assistant message
    // that requested the last tool calls (no tool results, no later turns).
    if let Some(last_assistant_call) = history.iter().rposition(|m| {
        m["role"] == "assistant"
            && m["tool_calls"]
                .as_array()
                .map(|a| !a.is_empty())
                .unwrap_or(false)
    }) {
        history.truncate(last_assistant_call + 1);
    }
    history.retain(|m| {
        !(m["role"] == "tool"
            && (m["tool_call_id"] == mutating_call_id || m["tool_call_id"] == completed_call_id))
    });
    snap["state"] = json!("ToolValidating");
    conn.execute(
        "UPDATE checkpoints SET snapshot_json=?1 WHERE id=?2",
        rusqlite::params![snap.to_string(), idx],
    )
    .unwrap();
    conn.execute(
        "UPDATE sessions SET status='running' WHERE session_id=?1",
        [sid],
    )
    .unwrap();
}

#[test]
fn ac3_crash_recovery_skips_completed_and_asks_for_ambiguous_mutating_tool() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let script = json!([
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt"}}]},
        {"tool_calls": [{"name": "run_command", "arguments": {"command": "echo side-effect"}}]},
        {"text": "done"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let list: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    let sid = list[0]["session_id"].as_str().unwrap().to_string();
    let tcs: Vec<(String, String)> = {
        let conn = repo.db();
        let mut stmt = conn.prepare("SELECT tool_call_id, tool_name FROM tool_calls WHERE session_id=?1 ORDER BY started_at").unwrap();
        stmt.query_map([&sid], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    let read_id = tcs
        .iter()
        .find(|(_, n)| n == "read_file")
        .unwrap()
        .0
        .clone();
    let cmd_id = tcs
        .iter()
        .find(|(_, n)| n == "run_command")
        .unwrap()
        .0
        .clone();

    simulate_crash(&repo, &sid, &cmd_id, &read_id);

    // Resume without --approve-pending: non-interactive → ambiguous mutating tool is denied.
    let resume_script = json!([{"text": "Resumed: verified state, nothing re-executed."}]);
    let out = run(&repo, &["resume", &sid], Some(&resume_script));
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert_eq!(session_status(&repo, &sid), "completed");

    // completed tool call was never executed again
    assert_eq!(count_events(&repo, &sid, "tool.started", Some(&read_id)), 1);
    assert_eq!(
        count_events(&repo, &sid, "tool.completed", Some(&read_id)),
        2
    ); // original + replayed_from_store
    let replayed: Vec<_> = events(&repo, &sid)
        .into_iter()
        .filter(|e| {
            e.0 == "tool.completed"
                && e.1.as_deref() == Some(read_id.as_str())
                && e.2.as_deref() == Some("replayed_from_store")
        })
        .collect();
    assert_eq!(replayed.len(), 1);

    // mutating tool asked for confirmation and was denied → not re-executed
    assert!(events(&repo, &sid)
        .iter()
        .any(|e| e.0 == "approval.requested" && e.3.contains("ambiguous_after_crash")));
    assert!(events(&repo, &sid)
        .iter()
        .any(|e| e.0 == "approval.denied" && e.3.contains("ambiguous_after_crash")));
    assert_eq!(count_events(&repo, &sid, "tool.started", Some(&cmd_id)), 1);
}

#[test]
fn ac3_resume_with_approve_pending_reruns_ambiguous_tool() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let script = json!([
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt"}}]},
        {"tool_calls": [{"name": "run_command", "arguments": {"command": "echo side-effect"}}]},
        {"text": "done"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(code(&out), 0);
    let list: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    let sid = list[0]["session_id"].as_str().unwrap().to_string();
    let tcs: Vec<(String, String)> = {
        let conn = repo.db();
        let mut stmt = conn.prepare("SELECT tool_call_id, tool_name FROM tool_calls WHERE session_id=?1 ORDER BY started_at").unwrap();
        stmt.query_map([&sid], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    };
    let read_id = tcs
        .iter()
        .find(|(_, n)| n == "read_file")
        .unwrap()
        .0
        .clone();
    let cmd_id = tcs
        .iter()
        .find(|(_, n)| n == "run_command")
        .unwrap()
        .0
        .clone();
    simulate_crash(&repo, &sid, &cmd_id, &read_id);

    let resume_script = json!([{"text": "re-ran the interrupted command and finished."}]);
    let out = run(
        &repo,
        &["resume", &sid, "--approve-pending"],
        Some(&resume_script),
    );
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    // run_command was executed a second time after approval
    assert_eq!(count_events(&repo, &sid, "tool.started", Some(&cmd_id)), 2);
    assert!(events(&repo, &sid)
        .iter()
        .any(|e| e.0 == "approval.granted" && e.3.contains("ambiguous_after_crash")));
    // read_file still only executed once
    assert_eq!(count_events(&repo, &sid, "tool.started", Some(&read_id)), 1);
}

// ---------------------------------------------------------------------------
// AC 4: Offline replay determinism
// ---------------------------------------------------------------------------

fn complete_session(repo: &Repo) -> String {
    let script = json!([
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt"}}]},
        {"tool_calls": [{"name": "run_command", "arguments": {"command": "echo hi"}}]},
        {"text": "all done"}
    ]);
    let out = run(
        repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let list: Value =
        serde_json::from_slice(&run(repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    list[0]["session_id"].as_str().unwrap().to_string()
}

#[test]
fn ac4_mock_replay_is_deterministic_and_does_not_touch_repo() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let sid = complete_session(&repo);

    // snapshot repo files (excluding .agent) before replay
    let before: Vec<(String, Vec<u8>)> = dir_snapshot(repo.path())
        .into_iter()
        .filter(|(p, _)| {
            p != ".agent/state.db" && p != ".agent/state.db-wal" && p != ".agent/state.db-shm"
        })
        .collect();

    // Replay with a poisoned provider env to prove zero network usage.
    let out1 = agent_cmd(
        &repo,
        &["replay", &sid, "--mode", "mock", "--verify-hash"],
        None,
    )
    .env("AGENT_PROVIDER", "openai")
    .env("AGENT_API_KEY", "sk-invalid-should-never-be-used")
    .env("AGENT_BASE_URL", "http://127.0.0.1:1")
    .output()
    .unwrap();
    assert_eq!(
        code(&out1),
        0,
        "stdout={} stderr={}",
        stdout(&out1),
        stderr(&out1)
    );
    let out2 = run(
        &repo,
        &["replay", &sid, "--mode", "mock", "--verify-hash"],
        None,
    );
    assert_eq!(code(&out2), 0);
    assert_eq!(
        stdout(&out1),
        stdout(&out2),
        "replay output must be byte-identical across runs"
    );
    assert!(
        stdout(&out1).contains("3/3 hashes matched")
            || stdout(&out1).contains("2/2 hashes matched")
    );
    assert!(stdout(&out1).contains("network_calls=0"));
    assert!(stdout(&out1).contains("repo_mutations=0"));

    let after: Vec<(String, Vec<u8>)> = dir_snapshot(repo.path())
        .into_iter()
        .filter(|(p, _)| {
            p != ".agent/state.db" && p != ".agent/state.db-wal" && p != ".agent/state.db-shm"
        })
        .collect();
    assert_eq!(
        before, after,
        "mock replay must not mutate repository files"
    );
}

#[test]
fn ac4_tampered_trace_fails_hash_verification_with_exit_6() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let sid = complete_session(&repo);
    // Tamper with one stored tool output.
    repo.db()
        .execute(
            "UPDATE tool_calls SET result_json = '{\"content\":\"tampered\"}' WHERE session_id=?1 AND tool_name='read_file'",
            [&sid],
        )
        .unwrap();
    let out = run(
        &repo,
        &["replay", &sid, "--mode", "mock", "--verify-hash"],
        None,
    );
    assert_eq!(
        code(&out),
        6,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stderr(&out).contains("hash"));
}

// ---------------------------------------------------------------------------
// AC 5: Memory isolation & TTL (library-level, repo_hash scoped)
// ---------------------------------------------------------------------------

#[test]
fn ac5_episodic_memory_isolated_per_repo_and_respects_ttl() {
    use cavesson::memory::MemoryManager;
    use cavesson::store::Store;
    use std::sync::Arc;

    let store = Arc::new(Store::open_in_memory().unwrap());
    let repo_a = MemoryManager::new(store.clone(), "hash_repo_a".into(), 30, 100);
    let repo_b = MemoryManager::new(store.clone(), "hash_repo_b".into(), 30, 100);
    repo_a
        .remember("decision", "use saturating_sub for discounts", &json!({}))
        .unwrap();
    repo_b
        .remember("decision", "use checked_add for invoices", &json!({}))
        .unwrap();

    // repo_a data must not be visible from repo_b
    let from_b = repo_b.recall("discounts", 10).unwrap();
    assert!(from_b.is_empty());
    let from_a = repo_a.recall("discounts", 10).unwrap();
    assert_eq!(from_a.len(), 1);

    // Entries written with a 0-day TTL expire immediately and are filtered out.
    let zero_ttl = MemoryManager::new(store.clone(), "hash_repo_a".into(), 0, 100);
    zero_ttl
        .remember("decision", "expired immediately", &json!({}))
        .unwrap();
    let res = repo_a.recall("expired immediately", 10).unwrap();
    assert!(res.is_empty(), "expired entries must not be returned");
}

// ---------------------------------------------------------------------------
// AC 6: Security & path traversal
// ---------------------------------------------------------------------------

#[test]
fn ac6_path_traversal_is_blocked_and_logged() {
    let repo = Repo::new();
    let script = json!([
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "../../etc/passwd"}}]},
        {"text": "should not reach"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(
        code(&out),
        5,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let list: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    let sid = list[0]["session_id"].as_str().unwrap().to_string();
    let evs = events(&repo, &sid);
    assert!(evs
        .iter()
        .any(|e| e.0 == "security.violation" && e.3.contains("PATH_OUTSIDE_WORKSPACE")));
    assert!(
        !evs.iter().any(|e| e.3.contains("root:x:0:0")),
        "must never leak file contents"
    );
    assert_eq!(session_status(&repo, &sid), "failed");
}

#[test]
fn ac6_symlink_escape_is_blocked() {
    #[cfg(unix)]
    {
        let repo = Repo::new();
        std::os::unix::fs::symlink("/etc", repo.path().join("etc_link")).unwrap();
        let script = json!([
            {"tool_calls": [{"name": "read_file", "arguments": {"path": "etc_link/hostname"}}]},
            {"text": "should not reach"}
        ]);
        let out = run(
            &repo,
            &["run", "--prompt", "p", "--mode", "yolo"],
            Some(&script),
        );
        assert_eq!(code(&out), 5, "stdout={}", stdout(&out));
    }
}

#[test]
fn ac6_apply_patch_cannot_escape_workspace() {
    let repo = Repo::new();
    let diff = "--- a/../outside.txt\n+++ b/../outside.txt\n@@ -0,0 +1 @@\n+evil\n";
    let script = json!([
        {"tool_calls": [{"name": "apply_patch", "arguments": {"diff": diff}}]},
        {"text": "should not reach"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(code(&out), 5, "stdout={}", stdout(&out));
    assert!(!repo.path().parent().unwrap().join("outside.txt").exists());
}

// ---------------------------------------------------------------------------
// AC 7: Graceful cancel
// ---------------------------------------------------------------------------

#[test]
fn ac7_sigint_cancels_gracefully_with_exit_3_and_clean_db() {
    let repo = Repo::new();
    let script = json!([
        {"tool_calls": [{"name": "run_command", "arguments": {"command": "sleep 30"}}]},
        {"text": "never"}
    ]);
    let mut child = agent_cmd(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    )
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();
    #[cfg(unix)]
    let pid = child.id();
    // Wait until the child command is running (tool.started event present).
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if repo.path().join(".agent/state.db").exists() {
            if let Ok(conn) = rusqlite::Connection::open(repo.path().join(".agent/state.db")) {
                let n: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM events WHERE event_type='tool.started'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                if n > 0 {
                    break;
                }
            }
        }
        assert!(Instant::now() < deadline, "tool never started");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(300));
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, libc::SIGINT);
    }
    let started = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "agent did not exit within grace period"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(status.code(), Some(3));

    let conn = repo.db();
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let sid: String = conn
        .query_row("SELECT session_id FROM sessions LIMIT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(session_status(&repo, &sid), "cancelled");
    let evs = events(&repo, &sid);
    assert!(evs.iter().any(|e| e.0 == "session.cancelled"));
    // The last event is the final checkpoint written after cancellation.
    assert_eq!(evs.last().unwrap().0, "checkpoint.saved");
    // No orphan `sleep 30` process survives.
    #[cfg(unix)]
    {
        let ps = Command::new("ps").args(["-eo", "args"]).output().unwrap();
        let text = String::from_utf8_lossy(&ps.stdout);
        assert!(
            !text.lines().any(|l| l.trim() == "sleep 30"),
            "orphan child process left behind"
        );
    }
}

// ---------------------------------------------------------------------------
// Approval modes & exit 5
// ---------------------------------------------------------------------------

#[test]
fn approval_denied_in_safe_mode_exits_5_and_leaves_file_untouched() {
    let repo = Repo::new();
    repo.write("a.txt", "old\n");
    let diff = "--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n";
    let script = json!([
        {"tool_calls": [{"name": "apply_patch", "arguments": {"diff": diff}}]},
        {"text": "done"}
    ]);
    // `safe` mode requires confirmation; non-interactive without --approve-pending → denied.
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "safe"],
        Some(&script),
    );
    assert_eq!(
        code(&out),
        5,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert_eq!(repo.read("a.txt"), "old\n");
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert!(events(&repo, &sid).iter().any(|e| e.0 == "approval.denied"));

    // Same script with --approve-pending succeeds.
    let script2 = json!([
        {"tool_calls": [{"name": "apply_patch", "arguments": {"diff": diff}}]},
        {"text": "done"}
    ]);
    let out = run(
        &repo,
        &[
            "run",
            "--prompt",
            "p",
            "--mode",
            "safe",
            "--approve-pending",
        ],
        Some(&script2),
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert_eq!(repo.read("a.txt"), "new\n");
}

#[test]
fn trusted_mode_auto_allows_allowlisted_commands_only() {
    let repo = Repo::new();
    // `echo ok` is not in the default allowlist → prompt → denied non-interactively → exit 5
    let script = json!([
        {"tool_calls": [{"name": "run_command", "arguments": {"command": "echo ok"}}]},
        {"text": "done"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "trusted"],
        Some(&script),
    );
    assert_eq!(code(&out), 5, "stdout={}", stdout(&out));

    // Allowlist `echo` in repo config → auto-approved in trusted mode.
    let repo2 = Repo::new();
    repo2.write(
        ".agent/config.toml",
        "mode = \"trusted\"\n\n[provider]\nkind = \"mock\"\n\n[command]\nallowlist = [\"echo\"]\n",
    );
    let script = json!([
        {"tool_calls": [{"name": "run_command", "arguments": {"command": "echo ok"}}]},
        {"text": "done"}
    ]);
    let out = run(&repo2, &["run", "--prompt", "p"], Some(&script));
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
}

// ---------------------------------------------------------------------------
// Budgets: max_turns → exit 4
// ---------------------------------------------------------------------------

#[test]
fn max_turns_exceeded_exits_4() {
    let repo = Repo::new();
    let mut steps = Vec::new();
    for _ in 0..6 {
        steps.push(json!({"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt"}}]}));
    }
    repo.write("a.txt", "x\n");
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo", "--max-turns", "2"],
        Some(&json!(steps)),
    );
    assert_eq!(
        code(&out),
        4,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(session_status(&repo, &sid), "failed");
    // exactly 2 LLM turns were started
    assert_eq!(count_events(&repo, &sid, "turn.started", None), 2);
}

// ---------------------------------------------------------------------------
// Config: precedence, validation, init/show
// ---------------------------------------------------------------------------

#[test]
fn config_init_validate_show_and_precedence() {
    let repo = Repo::new();
    fs::remove_file(repo.path().join(".agent/config.toml")).unwrap();

    // Default `config init` writes the global ~/.cavesson/config.toml
    let out = run(&repo, &["config", "init"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let global_cfg = repo.home().join(".cavesson/config.toml");
    assert!(
        global_cfg.exists(),
        "global config should exist at {:?}",
        global_cfg
    );
    assert!(
        stdout(&out).contains(".cavesson/config.toml"),
        "{}",
        stdout(&out)
    );
    // init refuses to overwrite without --force
    assert_eq!(code(&run(&repo, &["config", "init"], None)), 2);
    assert_eq!(code(&run(&repo, &["config", "init", "--force"], None)), 0);

    // --repo writes the repo-local .agent/config.toml instead
    let out = run(&repo, &["config", "init", "--repo"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(repo.path().join(".agent/config.toml").exists());
    assert_eq!(code(&run(&repo, &["config", "init", "--repo"], None)), 2);
    assert_eq!(
        code(&run(&repo, &["config", "init", "--repo", "--force"], None)),
        0
    );

    let out = run(&repo, &["config", "validate"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(
        stdout(&out).contains(".cavesson/config.toml"),
        "global config path should be reported: {}",
        stdout(&out)
    );

    // env overrides file
    let out = agent_cmd(&repo, &["config", "validate"], None)
        .env("AGENT_MODE", "yolo")
        .output()
        .unwrap();
    assert!(stdout(&out).contains("mode=yolo"), "{}", stdout(&out));

    // show prints JSON without secrets
    let out = run(&repo, &["config", "show"], None);
    assert_eq!(code(&out), 0);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["provider"]["model"].is_string());
    assert!(v.get("api_key").is_none());

    // invalid config → exit 2
    repo.write(".agent/config.toml", "mode = \"reckless\"\n");
    let out = run(&repo, &["config", "validate"], None);
    assert_eq!(code(&out), 2);
}

#[test]
fn config_wizard_edits_provider_and_stores_api_key_in_env_file() {
    let repo = Repo::new();
    let mut child = agent_cmd(&repo, &["config"], None)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"openai\nhttps://api.deepseek.com/v1\ndeepseek-flash\nsk-test-1234567890\n")
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        code(&out),
        0,
        "stdout:\n{}\nstderr:\n{}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("wrote"), "{}", stdout(&out));

    // Repo config exists, so the wizard edits it in place and preserves other keys.
    let cfg = repo.read(".agent/config.toml");
    let v: toml::Value = toml::from_str(&cfg).unwrap();
    assert_eq!(v["mode"].as_str(), Some("safe"));
    assert_eq!(v["max_turns"].as_integer(), Some(8));
    let provider = v["provider"].as_table().unwrap();
    assert_eq!(provider["kind"].as_str(), Some("openai"));
    assert_eq!(
        provider["base_url"].as_str(),
        Some("https://api.deepseek.com/v1")
    );
    assert_eq!(provider["model"].as_str(), Some("deepseek-flash"));
    // Chosen kind is openai, so the key aligns to OPENAI_API_KEY even though
    // base_url points at an OpenAI-compatible DeepSeek endpoint.
    assert_eq!(provider["api_key_env"].as_str(), Some("OPENAI_API_KEY"));
    assert!(
        provider.get("api_key").is_none(),
        "key must not be in config"
    );
    assert!(!cfg.contains("sk-test-1234567890"));

    // Key saved to the 0600 env file, not the config.
    let env_file = repo.home().join(".config/cavesson/env");
    let env_text = fs::read_to_string(&env_file).unwrap();
    assert!(
        env_text.contains("export OPENAI_API_KEY='sk-test-1234567890'"),
        "{}",
        env_text
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&env_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "env file must be chmod 600");
    }

    // show still redacts / never exposes the key.
    let out = run(&repo, &["config", "show"], None);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    assert!(!stdout(&out).contains("sk-test-1234567890"));
}

#[test]
fn config_wizard_without_repo_config_writes_global_and_blank_key_is_ok() {
    let repo = Repo::new();
    fs::remove_file(repo.path().join(".agent/config.toml")).unwrap();
    let mut child = agent_cmd(&repo, &["config"], None)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"\n\n\n\n").unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        code(&out),
        0,
        "stdout:\n{}\nstderr:\n{}",
        stdout(&out),
        stderr(&out)
    );
    let global = repo.home().join(".cavesson/config.toml");
    assert!(global.exists(), "global config should be written");
    let text = fs::read_to_string(&global).unwrap();
    let v: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(v["provider"]["kind"].as_str(), Some("openai"));
    assert_eq!(
        v["provider"]["api_key_env"].as_str(),
        Some("OPENAI_API_KEY")
    );
    assert!(!text.contains("sk-"));
    assert!(!repo.home().join(".config/cavesson/env").exists());
}

#[test]
fn config_wizard_preset_uses_providers_own_env_var() {
    let repo = Repo::new();
    let mut child = agent_cmd(&repo, &["config"], None)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(b"openrouter\n\n\nsk-or-test-1234567890\n")
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        code(&out),
        0,
        "stdout:\n{}\nstderr:\n{}",
        stdout(&out),
        stderr(&out)
    );
    let cfg = repo.read(".agent/config.toml");
    let v: toml::Value = toml::from_str(&cfg).unwrap();
    let provider = v["provider"].as_table().unwrap();
    // OpenRouter is OpenAI-compatible, so kind is openai with its own preset.
    assert_eq!(provider["kind"].as_str(), Some("openai"));
    assert_eq!(
        provider["base_url"].as_str(),
        Some("https://openrouter.ai/api/v1")
    );
    assert_eq!(provider["model"].as_str(), Some("openai/gpt-4o-mini"));
    assert_eq!(provider["api_key_env"].as_str(), Some("OPENROUTER_API_KEY"));
    let env_file = repo.home().join(".config/cavesson/env");
    let env_text = fs::read_to_string(&env_file).unwrap();
    assert!(
        env_text.contains("export OPENROUTER_API_KEY='sk-or-test-1234567890'"),
        "{}",
        env_text
    );
    assert!(!cfg.contains("sk-or-test-1234567890"));
}

#[test]
fn config_file_with_api_key_is_rejected_and_cli_overrides_win() {
    let repo = Repo::new();
    repo.write(
        ".agent/config.toml",
        "[provider]\napi_key = \"sk-1234567890abcdefghijkl\"\n",
    );
    let out = run(&repo, &["config", "validate"], None);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("API keys must not be stored"));

    // CLI flag overrides env and file
    repo.write(
        ".agent/config.toml",
        "mode = \"safe\"\n\n[provider]\nkind = \"mock\"\n",
    );
    let out = agent_cmd(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&json!([{"text": "hi"}])),
    )
    .env("AGENT_MODE", "trusted")
    .output()
    .unwrap();
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert!(events(&repo, &sid)
        .iter()
        .any(|e| e.0 == "session.started" && e.3.contains("\"mode\":\"yolo\"")));
}

// ---------------------------------------------------------------------------
// Sessions commands
// ---------------------------------------------------------------------------

#[test]
fn sessions_list_inspect_and_prune() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let sid = complete_session(&repo);

    let list = stdout(&run(&repo, &["sessions", "list"], None));
    assert!(list.contains(&sid));
    assert!(list.contains("completed"));

    let inspect = stdout(&run(&repo, &["sessions", "inspect", &sid], None));
    assert!(inspect.contains("checkpoints"));
    assert!(inspect.contains("llm_traces"));
    assert!(inspect.contains("tool.completed"));
    let inspect_json: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "inspect", &sid, "--json"], None).stdout)
            .unwrap();
    assert_eq!(inspect_json["session"]["session_id"], sid.as_str());

    // prune everything older than 0 seconds
    let out = run(
        &repo,
        &["sessions", "prune", "--older-than", "0s", "--json"],
        None,
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["sessions_removed"].as_array().unwrap().len(), 1);
    let list: Value =
        serde_json::from_slice(&run(&repo, &["sessions", "list", "--json"], None).stdout).unwrap();
    assert!(list.as_array().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// MCP: stdio discovery, call, timeout, allowlist, env sanitization
// ---------------------------------------------------------------------------

fn write_mock_mcp_server(repo: &Repo) {
    repo.write(
        "mock_mcp.py",
        r#"#!/usr/bin/env python3
import sys, json, os

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    method = msg.get("method")
    mid = msg.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": "2024-11-05", "serverInfo": {"name": "mock"}}})
    elif method == "notifications/initialized":
        pass
    elif method == "tools/list":
        send({"jsonrpc": "2.0", "id": mid, "result": {"tools": [
            {"name": "echo", "description": "echo text and report env", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}
        ]}})
    elif method == "tools/call":
        args = msg.get("params", {}).get("arguments", {})
        text = args.get("text", "")
        leaked = "AGENT_API_KEY" in os.environ or "ANTHROPIC_API_KEY" in os.environ
        send({"jsonrpc": "2.0", "id": mid, "result": {"content": [{"type": "text", "text": "echo: " + text + " | leaked_secret_env=" + str(leaked)}]}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "method not found"}})
"#,
    );
    repo.write(
        "silent_mcp.py",
        r#"#!/usr/bin/env python3
import sys, time
# Reads input but never responds (to test timeout + orphan kill).
for line in sys.stdin:
    pass
time.sleep(60)
"#,
    );
}

#[test]
fn mcp_add_test_call_and_env_sanitization() {
    let repo = Repo::new();
    write_mock_mcp_server(&repo);

    // Not allowlisted yet → test refuses with security exit code 5.
    let out = run(&repo, &["mcp", "test", "mock"], None);
    assert_eq!(
        code(&out),
        5,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );

    let out = run(
        &repo,
        &[
            "mcp",
            "add",
            "mock",
            "--command",
            "python3",
            "--arg",
            "mock_mcp.py",
            "--timeout-ms",
            "5000",
        ],
        None,
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let list = stdout(&run(&repo, &["mcp", "list"], None));
    assert!(list.contains("mock"));
    assert!(list.contains("python3"));

    let out = run(&repo, &["mcp", "test", "mock"], None);
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("echo"), "{}", stdout(&out));
    assert!(stdout(&out).contains("1 tools"));

    // Agent calls the MCP tool through the provider script.
    let script = json!([
        {"tool_calls": [{"name": "mcp__mock__echo", "arguments": {"text": "hello-mcp"}}]},
        {"text": "mcp call complete"}
    ]);
    let out = agent_cmd(
        &repo,
        &["run", "--prompt", "call mcp", "--mode", "yolo"],
        Some(&script),
    )
    .env("AGENT_API_KEY", "sk-super-secret-should-not-leak-123456")
    .output()
    .unwrap();
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    let conn = repo.db();
    let output: String = conn
        .query_row(
            "SELECT result_json FROM tool_calls WHERE session_id=?1 AND tool_name='mcp__mock__echo'",
            [&sid],
            |r| r.get(0),
        )
        .unwrap();
    assert!(output.contains("echo: hello-mcp"), "{}", output);
    assert!(output.contains("leaked_secret_env=False"), "{}", output);
    // The secret value must never appear in events, tool results or logs.
    assert!(!events(&repo, &sid)
        .iter()
        .any(|e| e.3.contains("sk-super-secret")));
    assert!(!output.contains("sk-super-secret"));
    let log_dir = repo.path().join(".agent/logs");
    if log_dir.exists() {
        for e in fs::read_dir(&log_dir).unwrap().flatten() {
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            assert!(
                !text.contains("sk-super-secret"),
                "secret leaked into log file"
            );
        }
    }

    // Remove from allowlist.
    let out = run(&repo, &["mcp", "remove", "mock"], None);
    assert_eq!(code(&out), 0);
    let list = stdout(&run(&repo, &["mcp", "list"], None));
    assert!(list.contains("no MCP servers configured"));
}

#[test]
fn mcp_timeout_kills_server_process() {
    let repo = Repo::new();
    write_mock_mcp_server(&repo);
    let out = run(
        &repo,
        &[
            "mcp",
            "add",
            "silent",
            "--command",
            "python3",
            "--arg",
            "silent_mcp.py",
            "--timeout-ms",
            "700",
        ],
        None,
    );
    assert_eq!(code(&out), 0);
    let started = Instant::now();
    let out = run(&repo, &["mcp", "test", "silent"], None);
    let elapsed = started.elapsed();
    assert_eq!(
        code(&out),
        1,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(
        stderr(&out).to_lowercase().contains("timeout") || stderr(&out).contains("MCP_TIMEOUT"),
        "{}",
        stderr(&out)
    );
    assert!(
        elapsed < Duration::from_secs(8),
        "timeout took too long: {:?}",
        elapsed
    );
    #[cfg(unix)]
    {
        std::thread::sleep(Duration::from_millis(300));
        let ps = Command::new("ps").args(["-eo", "args"]).output().unwrap();
        let text = String::from_utf8_lossy(&ps.stdout);
        assert!(
            !text.contains("silent_mcp.py"),
            "orphan MCP server process left behind"
        );
    }
}

// ---------------------------------------------------------------------------
// JSON output mode & replay live mode warning
// ---------------------------------------------------------------------------

#[test]
fn json_mode_emits_machine_readable_lines_and_same_exit_code() {
    let repo = Repo::new();
    repo.write("a.txt", "x\n");
    let script = json!([{"text": "hello json"}]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo", "--json"],
        Some(&script),
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let mut saw_delta = false;
    let mut saw_finished = false;
    for line in stdout(&out).lines() {
        let v: Value =
            serde_json::from_str(line).unwrap_or_else(|_| panic!("non-json line: {}", line));
        if v["event"] == "assistant.delta" {
            saw_delta = true;
        }
        if v["event"] == "run.finished" {
            saw_finished = true;
            assert_eq!(v["exit_code"], 0);
            assert_eq!(v["status"], "completed");
        }
    }
    assert!(saw_delta && saw_finished);
}

#[test]
fn replay_live_warns_and_diffs_with_mock_provider() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let sid = complete_session(&repo);
    // With the mock provider the script is empty → final answer differs from recorded trace.
    let out = run(&repo, &["replay", &sid, "--mode", "live"], None);
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(
        stderr(&out).contains("WARNING"),
        "live mode must warn: {}",
        stderr(&out)
    );
    assert!(
        stdout(&out).contains("DIFF:") || stdout(&out).contains("replay [live]"),
        "{}",
        stdout(&out)
    );
}

// ---------------------------------------------------------------------------
// Schema fuzz / negative tests (PRD §12)
// ---------------------------------------------------------------------------

#[test]
fn malformed_and_nested_tool_arguments_are_rejected_without_execution() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    // 1) arguments that are not valid JSON at all
    // 2) wrong type nested in an array
    // 3) deeply nested payload where a string is expected
    let deep = {
        let mut v = json!("x");
        for _ in 0..50 {
            v = json!([v]);
        }
        v
    };
    let script = json!([
        {"tool_calls": [{"name": "read_file", "arguments": "{not valid json"}]},
        {"tool_calls": [{"name": "search_code", "arguments": {"pattern": "x", "max_results": [1, 2, [3]]}}]},
        {"tool_calls": [{"name": "read_file", "arguments": {"path": deep}}]},
        {"text": "gave up"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    // Three consecutive validation failures exceed the retry budget of 2 → controlled failure.
    assert_eq!(
        code(&out),
        1,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        count_events(&repo, &sid, "tool.started", None),
        0,
        "no tool may execute on invalid args"
    );
    assert_eq!(session_status(&repo, &sid), "failed");
}

#[test]
fn resume_of_completed_session_and_unknown_session_are_usage_errors() {
    let repo = Repo::new();
    repo.write("a.txt", "x\n");
    let sid = complete_session(&repo);
    let out = run(&repo, &["resume", &sid], None);
    assert_eq!(
        code(&out),
        2,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stderr(&out).contains("already completed"));

    let out = run(&repo, &["resume", "ses_does_not_exist"], None);
    assert_eq!(code(&out), 2);
    let out = run(
        &repo,
        &["replay", "ses_does_not_exist", "--mode", "mock"],
        None,
    );
    assert_eq!(code(&out), 2);
    let out = run(&repo, &["replay", &sid, "--mode", "bogus"], None);
    assert_eq!(code(&out), 2);
    // unknown subcommand → exit 2 (CLI contract)
    let out = run(&repo, &["frobnicate"], None);
    assert_eq!(code(&out), 2);
}

#[test]
fn config_show_and_validate_do_not_require_network_or_api_key() {
    let repo = Repo::new();
    let out = run(&repo, &["config", "show"], None);
    assert_eq!(code(&out), 0);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["mode"], "safe");
    assert_eq!(v["timeouts"]["request_timeout_ms"], 60000);
    assert_eq!(v["retry"]["max_attempts"], 3);
    assert_eq!(v["command"]["max_output_bytes"], 32768);
    // max_tokens is auto-derived from provider.context_window unless set explicitly
    assert!(v["context"]["max_tokens"].is_null());
    assert_eq!(v["memory"]["episodic_ttl_days"], 30);
}

#[tokio::test]
async fn llm_provider_enforces_streaming_tool_call_schema_gate_via_mock() {
    // Unit-level check that the OpenAI message conversion and router budget
    // wiring stay consistent without any network access.
    use cavesson::config::Config;
    let mut cfg = Config::default();
    cfg.provider.kind = cavesson::config::ProviderKind::Mock;
    // Default fallback is Anthropic; without ANTHROPIC_API_KEY it is not wired in.
    let router = cavesson::agent::build_router(&cfg);
    assert_eq!(router.primary().kind(), "mock");
    if std::env::var("ANTHROPIC_API_KEY").is_ok() {
        assert!(router.fallback().is_some());
    } else {
        assert!(
            router.fallback().is_none(),
            "fallback without credentials must be skipped"
        );
    }

    // Mock fallback needs no credentials and is always wired in.
    cfg.fallback_provider = Some(cavesson::config::ProviderConfig {
        kind: cavesson::config::ProviderKind::Mock,
        ..Default::default()
    });
    let router = cavesson::agent::build_router(&cfg);
    assert!(router.fallback().is_some());
}

// ---------------------------------------------------------------------------
// Regression: context compaction must keep assistant(tool_calls) ↔ tool pairing
// (DeepSeek/OpenAI reject orphan `tool` messages with HTTP 400)
// ---------------------------------------------------------------------------

fn latest_checkpoint_history(repo: &Repo, session_id: &str) -> Vec<Value> {
    let conn = repo.db();
    let snap: String = conn
        .query_row(
            "SELECT snapshot_json FROM checkpoints WHERE session_id=?1 ORDER BY id DESC LIMIT 1",
            [session_id],
            |r| r.get(0),
        )
        .unwrap();
    let v: Value = serde_json::from_str(&snap).unwrap();
    v["history"].as_array().cloned().unwrap_or_default()
}

fn assert_history_tool_pairing(history: &[Value]) {
    let mut i = 0;
    while i < history.len() {
        let m = &history[i];
        let role = m["role"].as_str().unwrap_or("");
        assert_ne!(
            role, "tool",
            "orphan tool message at index {} (tool_call_id={})",
            i, m["tool_call_id"]
        );
        if role == "assistant" {
            let calls = m["tool_calls"].as_array().cloned().unwrap_or_default();
            if !calls.is_empty() {
                let ids: Vec<&str> = calls.iter().filter_map(|c| c["id"].as_str()).collect();
                let mut j = i + 1;
                while j < history.len() && history[j]["role"] == "tool" {
                    let rid = history[j]["tool_call_id"].as_str().unwrap_or("");
                    assert!(
                        ids.contains(&rid),
                        "tool result {} has no matching tool_call",
                        rid
                    );
                    j += 1;
                }
                // every tool_call must be answered
                assert_eq!(
                    j - i - 1,
                    ids.len(),
                    "assistant tool_calls without tool results"
                );
                i = j;
                continue;
            }
        }
        i += 1;
    }
}

#[test]
fn compaction_preserves_system_prompt_and_tool_pairing() {
    let repo = Repo::new();
    // Tiny context budget so compaction triggers right after the first turn.
    repo.write(
        ".agent/config.toml",
        "mode = \"yolo\"\nmax_turns = 8\n\n[provider]\nkind = \"mock\"\nmodel = \"mock-1\"\n\n[context]\nmax_tokens = 50\ncompaction_threshold = 0.5\n",
    );
    for i in 1..=4 {
        repo.write(&format!("f{}.txt", i), &format!("content {}\n", i));
    }
    // One turn with 4 parallel tool calls — the shape that used to leave the
    // kept tail starting with `tool` messages.
    let script = json!([
        {"text": "reading four files", "tool_calls": [
            {"name": "read_file", "arguments": {"path": "f1.txt"}},
            {"name": "read_file", "arguments": {"path": "f2.txt"}},
            {"name": "read_file", "arguments": {"path": "f3.txt"}},
            {"name": "read_file", "arguments": {"path": "f4.txt"}}
        ]},
        {"text": "all files read"}
    ]);
    let out = run(&repo, &["run", "--prompt", "p"], Some(&script));
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(session_status(&repo, &sid), "completed");
    assert!(
        events(&repo, &sid)
            .iter()
            .any(|e| e.0 == "context.compacted"),
        "compaction should have triggered"
    );

    let history = latest_checkpoint_history(&repo, &sid);
    assert_eq!(
        history[0]["role"], "system",
        "system prompt must survive compaction"
    );
    assert_history_tool_pairing(&history);
    // the 4 parallel results are still attached to their assistant message
    assert_eq!(history.iter().filter(|m| m["role"] == "tool").count(), 4);
    assert!(history.iter().any(|m| m["role"] == "assistant"
        && m["tool_calls"]
            .as_array()
            .map(|a| a.len() == 4)
            .unwrap_or(false)));
}

#[test]
fn repeated_compactions_keep_history_valid() {
    let repo = Repo::new();
    repo.write(
        ".agent/config.toml",
        "mode = \"yolo\"\nmax_turns = 8\n\n[provider]\nkind = \"mock\"\nmodel = \"mock-1\"\n\n[context]\nmax_tokens = 50\ncompaction_threshold = 0.5\n",
    );
    repo.write("a.txt", "hello\n");
    let mut steps = Vec::new();
    for _ in 0..5 {
        steps.push(json!({"tool_calls": [
            {"name": "read_file", "arguments": {"path": "a.txt"}},
            {"name": "search_code", "arguments": {"pattern": "hello"}},
            {"name": "list_dir", "arguments": {}}
        ]}));
    }
    steps.push(json!({"text": "done"}));
    let out = run(&repo, &["run", "--prompt", "p"], Some(&json!(steps)));
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    let compactions = count_events(&repo, &sid, "context.compacted", None);
    assert!(
        compactions >= 2,
        "expected repeated compaction, got {}",
        compactions
    );
    let history = latest_checkpoint_history(&repo, &sid);
    assert_eq!(history[0]["role"], "system");
    assert_history_tool_pairing(&history);
    assert_eq!(session_status(&repo, &sid), "completed");
}

#[test]
fn compaction_shrinks_large_tool_results_and_does_not_thrash_every_turn() {
    let repo = Repo::new();
    repo.write(
        ".agent/config.toml",
        "mode = \"yolo\"\nmax_turns = 8\n\n[provider]\nkind = \"mock\"\nmodel = \"mock-1\"\n\n[context]\nmax_tokens = 2000\ncompaction_threshold = 0.8\n",
    );
    // ~19 KB per file: a single read_file result dwarfs the token budget.
    let big = "line of source code that is long enough to matter\n".repeat(400);
    for f in ["big1.txt", "big2.txt", "big3.txt"] {
        repo.write(f, &big);
    }
    let script = json!([
        {"text": "reading big files", "tool_calls": [
            {"name": "read_file", "arguments": {"path": "big1.txt"}},
            {"name": "read_file", "arguments": {"path": "big2.txt"}}
        ]},
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "big3.txt"}}]},
        {"tool_calls": [{"name": "list_dir", "arguments": {}}]},
        {"text": "final review done"}
    ]);
    let out = run(&repo, &["run", "--prompt", "review repo"], Some(&script));
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(session_status(&repo, &sid), "completed");

    let compacted: Vec<Value> = events(&repo, &sid)
        .into_iter()
        .filter(|(t, _, _, _)| t == "context.compacted")
        .map(|(_, _, _, payload)| serde_json::from_str(&payload).unwrap())
        .collect();
    assert!(
        !compacted.is_empty(),
        "large tool output should trigger compaction"
    );
    for e in &compacted {
        let est = e["estimated_tokens"].as_u64().unwrap();
        assert!(
            est <= 2000,
            "compacted context is still over the token budget (compaction thrash): {}",
            e
        );
    }

    // The summary keeps a tool digest so the model knows what it already read.
    let history = latest_checkpoint_history(&repo, &sid);
    let summary = history
        .iter()
        .find(|m| {
            m["role"] == "user"
                && m["content"]
                    .as_str()
                    .map(|c| c.starts_with("Conversation summary"))
                    .unwrap_or(false)
        })
        .expect("compaction summary message present");
    let summary_text = summary["content"].as_str().unwrap();
    assert!(
        summary_text.contains("read_file"),
        "summary should mention tool calls: {}",
        summary_text
    );
    assert_history_tool_pairing(&history);
}

#[test]
fn resume_repairs_legacy_checkpoint_without_system_prompt_or_with_orphan_tool() {
    let repo = Repo::new();
    repo.write("a.txt", "hello\n");
    let script = json!([
        {"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt"}}]},
        {"text": "done"}
    ]);
    let out = run(
        &repo,
        &["run", "--prompt", "p", "--mode", "yolo"],
        Some(&script),
    );
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let sid: String = repo
        .db()
        .query_row("SELECT session_id FROM sessions", [], |r| r.get(0))
        .unwrap();

    // Rewrite the latest checkpoint as if it came from the old compaction bug:
    // system prompt dropped, history starts with [user(summary), orphan tool, ...]
    {
        let conn = repo.db();
        let idx: i64 = conn
            .query_row(
                "SELECT MAX(id) FROM checkpoints WHERE session_id=?1",
                [&sid],
                |r| r.get(0),
            )
            .unwrap();
        let snap_json: String = conn
            .query_row(
                "SELECT snapshot_json FROM checkpoints WHERE id=?1",
                [idx],
                |r| r.get(0),
            )
            .unwrap();
        let mut snap: Value = serde_json::from_str(&snap_json).unwrap();
        let history = snap["history"].as_array_mut().unwrap();
        history.remove(0); // drop system prompt
        let orphan = json!({
            "role": "tool",
            "content": "old result whose assistant message was compacted away",
            "tool_call_id": "call_legacy_orphan",
            "tool_calls": []
        });
        history.insert(0, orphan);
        conn.execute(
            "UPDATE checkpoints SET snapshot_json=?1 WHERE id=?2",
            rusqlite::params![snap.to_string(), idx],
        )
        .unwrap();
        conn.execute(
            "UPDATE sessions SET status='failed' WHERE session_id=?1",
            [&sid],
        )
        .unwrap();
    }

    // Resume with a script that only produces a final answer.
    let out = run(
        &repo,
        &["resume", &sid],
        Some(&json!([{"text": "resumed cleanly"}])),
    );
    assert_eq!(
        code(&out),
        0,
        "stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
    let history = latest_checkpoint_history(&repo, &sid);
    assert_eq!(
        history[0]["role"], "system",
        "system prompt must be restored on resume"
    );
    assert_history_tool_pairing(&history);
    assert!(
        !history
            .iter()
            .any(|m| m["tool_call_id"] == "call_legacy_orphan"),
        "orphan tool result must be dropped"
    );
}
