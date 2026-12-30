//! Tests for the shared engine (`cavesson::engine`) that backs the CLI loop,
//! the TUI and the GUI.

use cavesson::agent::EventSink;
use cavesson::engine::{ApprovalChoice, ChatOptions, Engine, UiEvent};
use serde_json::{json, Value};
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The mock provider reads `AGENT_MOCK_SCRIPT` from the environment, so tests
/// that set it must not run concurrently.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    events: Arc<Mutex<Vec<UiEvent>>>,
    sink: EventSink,
}

fn fixture(mode: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    fs::create_dir_all(root.join(".agent")).unwrap();
    fs::write(
        root.join(".agent/config.toml"),
        format!(
            "mode = \"{}\"\nmax_turns = 8\n\n[provider]\nkind = \"mock\"\nmodel = \"mock-1\"\n",
            mode
        ),
    )
    .unwrap();
    fs::write(root.join("a.txt"), "hello").unwrap();
    let events: Arc<Mutex<Vec<UiEvent>>> = Arc::default();
    let sink: EventSink = {
        let events = events.clone();
        Arc::new(move |e| events.lock().unwrap().push(e))
    };
    Fixture {
        _dir: dir,
        root,
        events,
        sink,
    }
}

async fn wait_for<F: Fn(&[UiEvent]) -> bool>(f: &Fixture, what: &str, pred: F) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        if pred(&f.events.lock().unwrap()) {
            return;
        }
        assert!(
            Instant::now() < end,
            "timed out waiting for {}: {:#?}",
            what,
            f.events.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn finished(ev: &[UiEvent]) -> usize {
    ev.iter()
        .filter(|e| matches!(e, UiEvent::EpisodeFinished { .. }))
        .count()
}

fn opts() -> ChatOptions {
    ChatOptions::default()
}

#[tokio::test]
async fn prompt_runs_an_episode_and_streams_events() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var(
        "AGENT_MOCK_SCRIPT",
        json!([
            {"tool_calls": [{"name": "read_file", "arguments": {"path": "a.txt"}}]},
            {"text": "all good"}
        ])
        .to_string(),
    );
    let f = fixture("yolo");
    let engine = Engine::start(f.root.clone(), opts(), f.sink.clone())
        .await
        .unwrap();
    std::env::remove_var("AGENT_MOCK_SCRIPT");
    assert!(engine.session_id().starts_with("ses_"));

    engine.submit("review".into());
    wait_for(&f, "episode end", |e| finished(e) == 1).await;
    // busy flag is cleared by the task guard right after the last event
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!engine.is_busy());

    let ev = f.events.lock().unwrap();
    assert!(ev
        .iter()
        .any(|e| matches!(e, UiEvent::EpisodeStarted { prompt } if prompt == "review")));
    assert!(ev.iter().any(|e| matches!(e, UiEvent::ToolStarted { name, summary } if name == "read_file" && summary == "a.txt")));
    assert!(ev
        .iter()
        .any(|e| matches!(e, UiEvent::ToolFinished { name, ok: true, .. } if name == "read_file")));
    let streamed: String = ev
        .iter()
        .filter_map(|e| match e {
            UiEvent::Delta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(streamed, "all good");
    match ev
        .iter()
        .find(|e| matches!(e, UiEvent::EpisodeFinished { .. }))
    {
        Some(UiEvent::EpisodeFinished {
            status,
            exit_code,
            final_answer,
            ..
        }) => {
            assert_eq!(status, "completed");
            assert_eq!(*exit_code, 0);
            assert_eq!(final_answer.as_deref(), Some("all good"));
        }
        _ => unreachable!(),
    }
    drop(ev);

    let hist = engine.history();
    assert_eq!(
        hist.first().map(|h| (h.role.as_str(), h.text.as_str())),
        Some(("user", "review"))
    );
    assert!(hist
        .iter()
        .any(|h| h.role == "tool_call" && h.text.contains("read_file")));
    assert!(hist
        .iter()
        .any(|h| h.role == "assistant" && h.text == "all good"));
    assert_eq!(engine.sessions().len(), 1);
    let info = engine.info();
    assert_eq!(
        (info.mode.as_str(), info.provider.as_str()),
        ("yolo", "mock")
    );
    assert!(info.turns >= 2 && info.input_tokens > 0);
}

#[tokio::test]
async fn blocked_path_does_not_end_the_session() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var(
        "AGENT_MOCK_SCRIPT",
        json!([
            {"tool_calls": [{"name": "read_file", "arguments": {"path": "../../etc/passwd"}}]},
            {"text": "recovered"}
        ])
        .to_string(),
    );
    let f = fixture("yolo");
    let engine = Engine::start(f.root.clone(), opts(), f.sink.clone())
        .await
        .unwrap();
    std::env::remove_var("AGENT_MOCK_SCRIPT");
    engine.submit("go".into());
    wait_for(&f, "episode end", |e| finished(e) == 1).await;
    let ev = f.events.lock().unwrap();
    assert!(ev.iter().any(|e| matches!(e, UiEvent::ToolFinished { ok: false, detail, .. } if detail.contains("PATH_OUTSIDE_WORKSPACE"))));
    assert!(ev
        .iter()
        .any(|e| matches!(e, UiEvent::EpisodeFinished { status, .. } if status == "completed")));
    assert!(!ev.iter().any(|e| matches!(e, UiEvent::Failed { .. })));
}

#[tokio::test]
async fn approval_round_trip_through_the_sink() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var(
        "AGENT_MOCK_SCRIPT",
        json!([
            {"tool_calls": [{"name": "run_command", "arguments": {"command": "echo hi-from-engine"}}]},
            {"text": "ran it"}
        ])
        .to_string(),
    );
    let f = fixture("safe");
    let engine = Engine::start(f.root.clone(), opts(), f.sink.clone())
        .await
        .unwrap();
    std::env::remove_var("AGENT_MOCK_SCRIPT");
    engine.submit("run it".into());

    wait_for(&f, "approval request", |e| {
        e.iter().any(|x| matches!(x, UiEvent::Approval { .. }))
    })
    .await;
    let id = f
        .events
        .lock()
        .unwrap()
        .iter()
        .find_map(|e| match e {
            UiEvent::Approval {
                id, tool, summary, ..
            } => {
                assert_eq!(tool, "run_command");
                assert!(summary.contains("echo hi-from-engine"), "{}", summary);
                Some(*id)
            }
            _ => None,
        })
        .unwrap();
    assert!(
        !engine.resolve_approval(id + 99, ApprovalChoice::Approve),
        "unknown id"
    );
    assert!(engine.resolve_approval(id, ApprovalChoice::Approve));
    wait_for(&f, "episode end", |e| finished(e) == 1).await;
    assert!(f.events.lock().unwrap().iter().any(
        |e| matches!(e, UiEvent::ToolFinished { name, ok: true, .. } if name == "run_command")
    ));
}

#[tokio::test]
async fn denied_approval_stops_the_episode_without_running_the_tool() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var(
        "AGENT_MOCK_SCRIPT",
        json!([{"tool_calls": [{"name": "run_command", "arguments": {"command": "touch should-not-exist"}}]}]).to_string(),
    );
    let f = fixture("safe");
    let engine = Engine::start(f.root.clone(), opts(), f.sink.clone())
        .await
        .unwrap();
    std::env::remove_var("AGENT_MOCK_SCRIPT");
    engine.submit("x".into());
    wait_for(&f, "approval", |e| {
        e.iter().any(|x| matches!(x, UiEvent::Approval { .. }))
    })
    .await;
    // Cancelling while an approval is pending denies it.
    engine.cancel();
    wait_for(&f, "episode end", |e| finished(e) == 1).await;
    assert!(!f.root.join("should-not-exist").exists());
    assert!(f
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, UiEvent::Failed { .. } | UiEvent::Cancelled)));
}

#[tokio::test]
async fn slash_commands_work_and_sessions_can_be_switched() {
    let f = fixture("yolo");
    let engine = Engine::start(f.root.clone(), opts(), f.sink.clone())
        .await
        .unwrap();
    let first = engine.session_id();

    engine.submit("/session".into());
    wait_for(&f, "/session output", |e| e.iter().any(|x| matches!(x, UiEvent::Log { message } if message.contains(&first) && message.contains("kind=chat")))).await;

    engine.submit("hello".into());
    wait_for(&f, "episode", |e| finished(e) == 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    engine.submit("/new".into());
    wait_for(&f, "new session", |e| {
        e.iter()
            .any(|x| matches!(x, UiEvent::Log { message } if message.starts_with("[new]")))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let second = engine.session_id();
    assert_ne!(first, second);
    assert!(engine.history().is_empty(), "a new session starts empty");
    assert_eq!(engine.sessions().len(), 2);

    engine.submit(format!("/resume {}", first));
    wait_for(&f, "resume", |e| {
        e.iter()
            .any(|x| matches!(x, UiEvent::Log { message } if message.starts_with("[resume]")))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(engine.session_id(), first);
    assert!(engine
        .history()
        .iter()
        .any(|h| h.role == "user" && h.text == "hello"));
    // the latest Session event reports the switch
    let last = f.events.lock().unwrap().iter().rev().find_map(|e| match e {
        UiEvent::Session { info } => Some(info.session_id.clone()),
        _ => None,
    });
    assert_eq!(last.as_deref(), Some(first.as_str()));

    engine.submit("/exit".into());
    wait_for(&f, "exit", |e| {
        e.iter().any(|x| matches!(x, UiEvent::ExitRequested))
    })
    .await;
    let summary = engine.close().await;
    assert!(
        summary.contains("Session closed") && summary.contains(&first),
        "{}",
        summary
    );
    assert!(summary.contains(&format!("cavesson chat --session {}", first)));
}

#[tokio::test]
async fn a_second_request_while_busy_is_rejected_politely() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var(
        "AGENT_MOCK_SCRIPT",
        json!([{"tool_calls": [{"name": "run_command", "arguments": {"command": "echo x"}}]}, {"text": "done"}]).to_string(),
    );
    let f = fixture("safe");
    let engine = Engine::start(f.root.clone(), opts(), f.sink.clone())
        .await
        .unwrap();
    std::env::remove_var("AGENT_MOCK_SCRIPT");
    engine.submit("first".into());
    wait_for(&f, "approval", |e| {
        e.iter().any(|x| matches!(x, UiEvent::Approval { .. }))
    })
    .await;
    assert!(engine.is_busy());
    engine.submit("second".into());
    assert!(f
        .events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, UiEvent::Log { message } if message.contains("busy"))));
    engine.cancel();
    wait_for(&f, "episode end", |e| finished(e) == 1).await;
}

#[tokio::test]
async fn bad_configuration_is_reported_as_an_error() {
    let f = fixture("yolo");
    fs::write(f.root.join(".agent/config.toml"), "mode = [broken").unwrap();
    let err = Engine::start(f.root.clone(), opts(), f.sink.clone())
        .await
        .err()
        .expect("must fail");
    assert!(!err.to_string().is_empty());
    let _: Value = json!({}); // keep serde_json import used
}
