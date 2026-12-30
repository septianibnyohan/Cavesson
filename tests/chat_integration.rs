//! Integration tests for the interactive chat loop (`agent chat`).
//! Non-TTY mode reads one prompt per stdin line, so the loop can be driven
//! deterministically with the mock provider.

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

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
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("AGENT_BASE_URL");
    if let Some(s) = script {
        c.env("AGENT_MOCK_SCRIPT", serde_json::to_string(s).unwrap());
    }
    c
}

/// Run `agent chat` feeding `stdin` lines, returning the process output.
fn chat(repo: &Repo, args: &[&str], stdin: &str, script: Option<&Value>) -> Output {
    let mut c = agent_cmd(repo, args, script);
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().expect("spawn agent chat");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().expect("wait agent chat")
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

fn sessions(repo: &Repo) -> Vec<(String, String, String, String, u32, String)> {
    let conn = repo.db();
    let mut stmt = conn
        .prepare("SELECT session_id, status, kind, prompt, turn, mode FROM sessions ORDER BY created_at, session_id")
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, u32>(4)?,
                r.get::<_, String>(5)?,
            ))
        })
        .unwrap();
    rows.map(|r| r.unwrap()).collect()
}

fn event_types(repo: &Repo, session_id: &str) -> Vec<(String, Option<u32>, Option<String>)> {
    let conn = repo.db();
    let mut stmt = conn
        .prepare(
            "SELECT event_type, turn_id, status FROM events WHERE session_id = ?1 ORDER BY seq_id",
        )
        .unwrap();
    let rows = stmt
        .query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap();
    rows.map(|r| r.unwrap()).collect()
}

fn traces(repo: &Repo, session_id: &str) -> Vec<Value> {
    let conn = repo.db();
    let mut stmt = conn
        .prepare("SELECT request_json FROM llm_traces WHERE session_id = ?1 ORDER BY id")
        .unwrap();
    let rows = stmt
        .query_map([session_id], |r| r.get::<_, String>(0))
        .unwrap();
    rows.map(|r| serde_json::from_str::<Value>(&r.unwrap()).unwrap())
        .collect()
}

// ---------------------------------------------------------------------------
// Multi-episode loop keeps history in the same session
// ---------------------------------------------------------------------------

#[test]
fn chat_two_prompts_keep_history_in_same_session() {
    let repo = Repo::new();
    let script = json!([
        {"text": "first reply"},
        {"text": "second reply"}
    ]);
    let out = chat(
        &repo,
        &["chat"],
        "first prompt\nsecond prompt\n/exit\n",
        Some(&script),
    );
    assert_eq!(
        code(&out),
        0,
        "stdout:\n{}\nstderr:\n{}",
        stdout(&out),
        stderr(&out)
    );

    let ss = sessions(&repo);
    assert_eq!(ss.len(), 1, "one chat session expected, got {:?}", ss);
    let (sid, status, kind, prompt, turn, _mode) = &ss[0];
    assert_eq!(kind, "chat");
    assert_eq!(status, "completed", "session finalized on /exit");
    assert_eq!(prompt, "first prompt", "first prompt kept as session title");
    assert_eq!(*turn, 2, "two LLM turns across two episodes");

    let evs = event_types(&repo, sid);
    let count = |t: &str| evs.iter().filter(|(ty, _, _)| ty == t).count();
    assert_eq!(count("chat.prompt"), 2, "two episodes: {:?}", evs);
    assert_eq!(count("episode.completed"), 2);
    assert_eq!(count("session.completed"), 1, "finalized once on /exit");
    // turn ids are monotonic across episodes (1, 2), episode boundary is separate.
    let turns_started: Vec<u32> = evs
        .iter()
        .filter(|(t, _, _)| t == "turn.started")
        .filter_map(|(_, tid, _)| *tid)
        .collect();
    assert_eq!(turns_started, vec![1, 2]);

    // The second LLM request must contain the first episode's exchange.
    let tr = traces(&repo, sid);
    assert_eq!(tr.len(), 2);
    let msgs = tr[1]["messages"].as_array().unwrap();
    let roles: Vec<&str> = msgs.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["system", "user", "assistant", "user"]);
    assert_eq!(msgs[1]["content"], "first prompt");
    assert_eq!(msgs[2]["content"], "first reply");
    assert_eq!(msgs[3]["content"], "second prompt");

    let out_s = stdout(&out);
    assert!(out_s.contains("first reply"), "stdout: {}", out_s);
    assert!(out_s.contains("second reply"), "stdout: {}", out_s);
}

#[test]
fn chat_eof_finalizes_session_like_exit() {
    let repo = Repo::new();
    let script = json!([{"text": "only reply"}]);
    let out = chat(
        &repo,
        &["chat", "--mode", "yolo", "--max-turns", "8"],
        "hello\n",
        Some(&script),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let ss = sessions(&repo);
    assert_eq!(ss.len(), 1);
    assert_eq!(ss[0].1, "completed");
    assert!(event_types(&repo, &ss[0].0)
        .iter()
        .any(|(t, _, _)| t == "session.completed"));
}

// ---------------------------------------------------------------------------
// Slash commands
// ---------------------------------------------------------------------------

#[test]
fn chat_slash_commands_run_without_calling_the_provider() {
    let repo = Repo::new();
    let out = chat(
        &repo,
        &["chat"],
        "/help\n/session\n/mode yolo\n/mode\n/model mock-2\n/model\n/cost\n/context\n/compact\n/sessions\n/exit\n",
        None,
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let out_s = stdout(&out);
    assert!(out_s.contains("Interactive commands:"), "{}", out_s);
    assert!(out_s.contains("mode → yolo"), "{}", out_s);
    assert!(out_s.contains("model → mock-2"), "{}", out_s);
    assert!(out_s.contains("kind=chat"), "{}", out_s);
    assert!(out_s.contains("context: no conversation yet"), "{}", out_s);
    // No LLM calls were made.
    let sid = &sessions(&repo)[0].0;
    assert!(traces(&repo, sid).is_empty());
    assert!(!event_types(&repo, sid)
        .iter()
        .any(|(t, _, _)| t == "turn.started"));
}

#[test]
fn chat_unknown_slash_command_is_reported_and_loop_continues() {
    let repo = Repo::new();
    let script = json!([{"text": "ok"}]);
    let out = chat(
        &repo,
        &["chat"],
        "/frobnicate\nreal prompt\n/exit\n",
        Some(&script),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let out_s = stdout(&out);
    assert!(out_s.contains("unknown command"), "{}", out_s);
    assert!(out_s.contains("ok"), "{}", out_s);
    let sid = &sessions(&repo)[0].0;
    assert_eq!(traces(&repo, sid).len(), 1);
}

#[test]
fn chat_prompt_starting_with_path_is_not_a_slash_command() {
    let repo = Repo::new();
    let script = json!([{"text": "looked"}]);
    let out = chat(
        &repo,
        &["chat"],
        "/etc/hosts please read this\n/exit\n",
        Some(&script),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let sid = &sessions(&repo)[0].0;
    let tr = traces(&repo, sid);
    assert_eq!(tr.len(), 1, "path-like prompt must reach the provider");
    assert_eq!(
        tr[0]["messages"][1]["content"],
        "/etc/hosts please read this"
    );
}

#[test]
fn chat_new_and_resume_sessions() {
    let repo = Repo::new();
    let script = json!([{"text": "a1"}, {"text": "a2"}]);
    let out = chat(
        &repo,
        &["chat"],
        "prompt one\n/new\nprompt two\n/exit\n",
        Some(&script),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let ss = sessions(&repo);
    assert_eq!(ss.len(), 2, "two chat sessions: {:?}", ss);
    let first = ss.iter().find(|s| s.3 == "prompt one").unwrap();
    let second = ss.iter().find(|s| s.3 == "prompt two").unwrap();
    assert_eq!(first.1, "completed", "/new closes the previous session");
    assert_eq!(second.1, "completed");

    // Resume the first session and add a follow-up prompt.
    let sid = first.0.clone();
    let script2 = json!([{"text": "a3"}]);
    let out = chat(
        &repo,
        &["chat", "--session", &sid],
        "follow up\n/exit\n",
        Some(&script2),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let tr = traces(&repo, &sid);
    assert_eq!(tr.len(), 2);
    let msgs = tr[1]["messages"].as_array().unwrap();
    assert_eq!(msgs[1]["content"], "prompt one");
    assert_eq!(msgs[3]["content"], "follow up");

    // A one-shot session is rejected by `agent chat --session`.
    let script3 = json!([{"text": "oneshot"}]);
    let mut c = agent_cmd(&repo, &["run", "--prompt", "one-shot"], Some(&script3));
    let out = c.output().unwrap();
    assert_eq!(code(&out), 0);
    let one_shot_id = sessions(&repo)
        .into_iter()
        .find(|s| s.2 == "oneshot")
        .unwrap()
        .0;
    let out = chat(&repo, &["chat", "--session", &one_shot_id], "", None);
    assert_eq!(
        code(&out),
        2,
        "non-chat session is a usage error: {}",
        stderr(&out)
    );
}

#[test]
fn chat_continue_last_resumes_latest_chat_session() {
    let repo = Repo::new();
    let script = json!([{"text": "r1"}, {"text": "r2"}]);
    let out = chat(&repo, &["chat"], "initial\n/exit\n", Some(&script));
    assert_eq!(code(&out), 0);
    let sid = sessions(&repo)[0].0.clone();
    let script2 = json!([{"text": "r2"}]);
    let out = chat(
        &repo,
        &["chat", "--continue"],
        "again\n/exit\n",
        Some(&script2),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    // Still one session, now with two episodes / two traces.
    assert_eq!(sessions(&repo).len(), 1);
    let tr = traces(&repo, &sid);
    assert_eq!(tr.len(), 2);
    assert_eq!(tr[1]["messages"][1]["content"], "initial");
    assert_eq!(tr[1]["messages"][3]["content"], "again");
}

// ---------------------------------------------------------------------------
// Failed episode keeps the loop alive
// ---------------------------------------------------------------------------

#[test]
fn chat_denied_approval_fails_episode_but_loop_continues() {
    let repo = Repo::new();
    // Non-interactive safe mode: mutating tool is denied → episode fails (exit 5).
    let script = json!([
        {"text": "patching", "tool_calls": [{"name": "apply_patch", "arguments": {"diff": "--- a/f.txt\n+++ b/f.txt\n@@ -1 +1 @@\n-x\n+y\n"}}]},
        {"text": "second episode ok"}
    ]);
    let out = chat(
        &repo,
        &["chat"],
        "please patch\nsecond prompt\n/exit\n",
        Some(&script),
    );
    assert_eq!(
        code(&out),
        0,
        "REPL itself exits 0; stderr:\n{}",
        stderr(&out)
    );
    let out_s = stdout(&out);
    assert!(
        out_s.contains("approval denied"),
        "expected approval denial, stdout:\n{}",
        out_s
    );
    assert!(out_s.contains("second episode ok"), "stdout:\n{}", out_s);
    let ss = sessions(&repo);
    assert_eq!(ss[0].1, "completed");
    let evs = event_types(&repo, &ss[0].0);
    assert!(evs.iter().any(|(t, _, _)| t == "session.failed"));
    assert_eq!(
        evs.iter()
            .filter(|(t, _, _)| t == "episode.completed")
            .count(),
        1
    );
}

#[test]
fn chat_max_turns_budget_is_per_episode() {
    let repo = Repo::new();
    // Episode 1: model keeps calling a read tool forever → budget exit 4 after 2 turns.
    // Episode 2: final answer.
    let script = json!([
        {"text": "read", "tool_calls": [{"name": "read_file", "arguments": {"path": "missing.txt"}}]},
        {"text": "read", "tool_calls": [{"name": "read_file", "arguments": {"path": "missing.txt"}}]},
        {"text": "final after budget"}
    ]);
    let out = chat(
        &repo,
        &["chat", "--max-turns", "2"],
        "loop forever\nnow finish\n/exit\n",
        Some(&script),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let out_s = stdout(&out);
    assert!(out_s.contains("max_turns reached"), "stdout:\n{}", out_s);
    assert!(out_s.contains("final after budget"), "stdout:\n{}", out_s);
    let ss = sessions(&repo);
    assert_eq!(ss[0].1, "completed");
    // Episode 2 had its own turn budget (turn id 3 used and completed).
    let evs = event_types(&repo, &ss[0].0);
    assert!(evs
        .iter()
        .any(|(t, tid, _)| t == "episode.completed" && *tid == Some(3)));
}

// ---------------------------------------------------------------------------
// JSON mode
// ---------------------------------------------------------------------------

#[test]
fn chat_json_mode_emits_jsonl_events() {
    let repo = Repo::new();
    let script = json!([{"text": "json reply"}]);
    let out = chat(
        &repo,
        &["chat", "--json"],
        "hello json\n/exit\n",
        Some(&script),
    );
    assert_eq!(code(&out), 0, "stderr:\n{}", stderr(&out));
    let lines: Vec<Value> = stdout(&out)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    assert!(
        lines.iter().any(|v| v["event"] == "chat.started"),
        "lines: {:?}",
        lines
    );
    assert!(lines
        .iter()
        .any(|v| v["event"] == "chat.episode_finished" && v["status"] == "completed"));
    assert!(lines.iter().any(|v| v["event"] == "chat.finished"));
}

// ---------------------------------------------------------------------------
// SIGINT cancels the active episode but keeps the REPL alive
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn chat_sigint_cancels_episode_but_repl_survives() {
    use std::time::Duration;

    let repo = Repo::new();
    let script = json!([
        {"text": "sleeping", "tool_calls": [{"name": "run_command", "arguments": {"command": "sleep 10"}}]},
        {"text": "after cancel reply"}
    ]);
    let mut c = agent_cmd(
        &repo,
        &["chat", "--mode", "yolo", "--max-turns", "4"],
        Some(&script),
    );
    c.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().expect("spawn agent chat");
    let pid = child.id();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"run a long command\n")
        .unwrap();
    child.stdin.as_mut().unwrap().flush().unwrap();

    // Let the episode reach the long-running tool, then interrupt it once.
    std::thread::sleep(Duration::from_millis(800));
    let st = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .expect("kill -INT");
    assert!(st.success()); // process is still alive → SIGINT delivered to the REPL
    std::thread::sleep(Duration::from_millis(1500));

    // The REPL must still accept prompts and exit cleanly on /exit.
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"second prompt\n/exit\n")
        .unwrap();
    child.stdin.as_mut().unwrap().flush().unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().expect("wait agent chat");
    let out_s = stdout(&out);
    assert_eq!(
        code(&out),
        0,
        "stdout:\n{}\nstderr:\n{}",
        out_s,
        stderr(&out)
    );
    assert!(
        out_s.contains("cancelled gracefully"),
        "expected graceful cancel, stdout:\n{}",
        out_s
    );
    assert!(
        out_s.contains("after cancel reply"),
        "REPL did not continue after cancel, stdout:\n{}",
        out_s
    );
    let ss = sessions(&repo);
    assert_eq!(ss.len(), 1);
    assert_eq!(
        ss[0].1, "completed",
        "session finalized by /exit after cancel"
    );
    let evs = event_types(&repo, &ss[0].0);
    assert!(evs.iter().any(|(t, _, _)| t == "session.cancelled"));
    assert_eq!(
        evs.iter()
            .filter(|(t, _, _)| t == "episode.completed")
            .count(),
        1
    );
}

// ---------------------------------------------------------------------------
// Interactive TTY: Ctrl+J inserts a newline, Enter submits (PTY test)
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn chat_tty_ctrl_j_inserts_newline_and_enter_submits() {
    // Drive the real binary under a pseudo-terminal using python's pty module.
    let repo = Repo::new();
    let py = r#"
import os, pty, sys, time, select, json, signal

bin_path, repo, script = sys.argv[1], sys.argv[2], sys.argv[3]
pid, fd = pty.fork()
if pid == 0:
    os.chdir(repo)
    env = dict(os.environ)
    env["AGENT_MOCK_SCRIPT"] = script
    for k in ("AGENT_API_KEY", "AGENT_MODE", "AGENT_PROVIDER", "AGENT_MODEL", "ANTHROPIC_API_KEY"):
        env.pop(k, None)
    os.execve(bin_path, [bin_path, "chat", "--mode", "yolo", "--max-turns", "4"], env)

signal.alarm(30)
buf = b""
def pump(until, timeout=15.0):
    global buf
    end = time.time() + timeout
    while time.time() < end:
        if until in buf:
            return True
        r, _, _ = select.select([fd], [], [], 0.2)
        if r:
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
    return until in buf

# wait for the banner/prompt, then type a two-line prompt:
# Ctrl+J (0x0a) inserts a newline, Enter (0x0d) submits the whole buffer.
pump(b"Enter sends")
time.sleep(0.3)
os.write(fd, b"line one\x0aline two\r")
pump(b"got multiline reply")
time.sleep(0.3)
os.write(fd, b"/exit\r")
# drain until the child closes the pty, then reap it
end = time.time() + 10.0
while time.time() < end:
    r, _, _ = select.select([fd], [], [], 0.2)
    if not r:
        continue
    try:
        chunk = os.read(fd, 4096)
    except OSError:
        break
    if not chunk:
        break
    buf += chunk
_, status = os.waitpid(pid, 0)
out = buf.decode("utf-8", "replace")
print(json.dumps({"status": os.waitstatus_to_exitcode(status), "out": out}))
"#;
    let script = json!([{"text": "got multiline reply"}]).to_string();
    let output = Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(BIN)
        .arg(repo.path())
        .arg(&script)
        .env("HOME", repo.home.path())
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .output()
        .expect("python3 is required for the PTY test");
    if !output.status.success() {
        panic!(
            "pty harness failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let v: Value = serde_json::from_slice(&output.stdout).expect("pty harness json");
    let out = v["out"].as_str().unwrap_or_default().to_string();
    assert_eq!(v["status"], 0, "chat exit status (output: {})", out);
    assert!(
        out.contains("got multiline reply"),
        "model reply not rendered in pty: {}",
        out
    );
    // The provider saw ONE prompt with an embedded newline (Ctrl+J), not two prompts.
    let sid = sessions(&repo)[0].0.clone();
    let tr = traces(&repo, &sid);
    assert_eq!(
        tr.len(),
        1,
        "expected 1 LLM turn, got {}: {}",
        tr.len(),
        out
    );
    let user = tr[0]["messages"][1]["content"].as_str().unwrap();
    assert_eq!(user, "line one\nline two");
}
