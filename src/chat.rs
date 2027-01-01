//! Interactive chat REPL (`cavesson chat`): a persistent input loop where every
//! prompt is an *episode* of the same chat session.
//!
//! Highlights:
//! * Enter submits, **Ctrl+J inserts a newline** (Goose-style multi-line input),
//!   `backslash-enter` / `alt+enter` are available as fallbacks via
//!   `[interactive].newline_key`.
//! * Ctrl+C cancels the active episode (graceful checkpoint) instead of
//!   killing the REPL; a second Ctrl+C exits. Ctrl+D / `/exit` closes the
//!   session.
//! * Slash commands (`/help`, `/mode`, `/model`, `/cost`, `/compact`, ...).
//! * Non-TTY stdin is read line-by-line (one prompt per line) so the REPL can
//!   be scripted and integration-tested; `--json` emits JSONL events.
//!
//! This module is only the **CLI layer**: it owns the line editor (Ctrl+J /
//! Ctrl+C handling), pipes, history and JSONL framing, then hands every prompt,
//! `/command` and episode to the single chat machine in [`crate::engine`]. It
//! deliberately contains no agent/session logic of its own, so `cavesson chat`,
//! `cavesson tui` and the GUI cannot drift apart.

use crate::agent::{Agent, CancelHandle, Ui};
use crate::config::{self, CliOverrides, InteractiveConfig};
use crate::engine::{self, ChatOptions, SlashAction};
use crate::error::{Result, EXIT_OK};
use crate::observe;
use crate::security::SecretRedactor;
use rustyline::error::ReadlineError;
use rustyline::{Cmd, DefaultEditor, EventHandler, KeyCode, KeyEvent, Modifiers};
use serde_json::json;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

enum InputResult {
    Line(String),
    Interrupted,
    Eof,
}

fn history_path(cfg: &InteractiveConfig, root: &Path) -> PathBuf {
    if cfg.history_file.trim().is_empty() {
        dirs::data_local_dir()
            .unwrap_or_else(|| root.join(".agent"))
            .join("cavesson")
            .join("history")
    } else {
        let p = PathBuf::from(&cfg.history_file);
        if p.is_absolute() {
            p
        } else {
            root.join(p)
        }
    }
}

fn build_editor(
    cfg: &InteractiveConfig,
    history_path: &Path,
) -> std::result::Result<DefaultEditor, Box<dyn std::error::Error>> {
    let rl_cfg = rustyline::Config::builder()
        .max_history_size(cfg.history_size.max(1))?
        .history_ignore_dups(true)?
        .auto_add_history(false)
        .build();
    let mut editor = DefaultEditor::with_config(rl_cfg)?;

    // Enter always submits the whole (possibly multi-line) buffer.
    editor.bind_sequence(
        KeyEvent(KeyCode::Enter, Modifiers::NONE),
        EventHandler::Simple(Cmd::AcceptLine),
    );

    if cfg.multiline {
        match cfg.newline_key.as_str() {
            // Goose-style: Ctrl+J inserts '\n' (LF arrives as Ctrl+J in raw mode).
            "alt+enter" => {
                editor.bind_sequence(
                    KeyEvent(KeyCode::Enter, Modifiers::ALT),
                    EventHandler::Simple(Cmd::Newline),
                );
            }
            // "backslash-enter" is handled in `read_tty_line`; keep default Enter.
            "backslash-enter" => {}
            _ => {
                editor.bind_sequence(KeyEvent::ctrl('j'), EventHandler::Simple(Cmd::Newline));
            }
        }
    }

    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = editor.load_history(history_path);
    Ok(editor)
}

fn save_history(editor: &mut DefaultEditor, history_path: &Path) {
    if let Some(parent) = history_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = editor.save_history(history_path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(history_path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Read one prompt from the TTY editor. With `backslash-enter`, a trailing
/// backslash continues on the next line; Ctrl+J multi-line is handled inside
/// rustyline itself.
fn read_tty_line(
    editor: &mut DefaultEditor,
    cfg: &InteractiveConfig,
    redactor: &SecretRedactor,
) -> InputResult {
    let mut buf = String::new();
    loop {
        let prompt = if buf.is_empty() { "❯ " } else { "  │ " };
        match editor.readline(prompt) {
            Ok(line) => {
                if cfg.multiline && cfg.newline_key == "backslash-enter" && line.ends_with('\\') {
                    buf.push_str(&line[..line.len() - 1]);
                    buf.push('\n');
                    continue;
                }
                if buf.is_empty() {
                    buf = line;
                } else {
                    buf.push_str(&line);
                }
                if !buf.trim().is_empty() {
                    let redacted = redactor.redact(&buf);
                    let _ = editor.add_history_entry(redacted);
                }
                return InputResult::Line(buf);
            }
            Err(ReadlineError::Interrupted) => return InputResult::Interrupted,
            Err(ReadlineError::Eof) => return InputResult::Eof,
            Err(e) => {
                eprintln!("input error: {}", e);
                return InputResult::Eof;
            }
        }
    }
}

async fn read_pipe_line() -> InputResult {
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) => InputResult::Eof,
            Ok(_) => InputResult::Line(line.trim_end_matches(['\n', '\r']).to_string()),
            Err(_) => InputResult::Eof,
        }
    })
    .await
    .unwrap_or(InputResult::Eof)
}

// ---------------------------------------------------------------------------
// Signals
// ---------------------------------------------------------------------------

/// Chat-aware signal handling:
/// * SIGINT while an episode is active → cancel that episode only; REPL lives.
/// * second SIGINT (or SIGINT while idle) → exit 130.
/// * SIGTERM → cancel active episode and exit 143 after the grace period.
fn spawn_chat_signal_handler(cancel: CancelHandle, active: Arc<AtomicBool>, grace_ms: u64) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigint = match signal(SignalKind::interrupt()) {
                Ok(s) => s,
                Err(_) => return,
            };
            let mut sigterm = match signal(SignalKind::terminate()) {
                Ok(s) => s,
                Err(_) => return,
            };
            loop {
                tokio::select! {
                    _ = sigint.recv() => {
                        if active.load(Ordering::SeqCst) {
                            if cancel.is_cancelled() {
                                eprintln!("\n^C again — exiting");
                                std::process::exit(130);
                            }
                            eprintln!("\n^C received — cancelling current turn (press Ctrl+C again to exit)");
                            cancel.cancel();
                        } else {
                            eprintln!("\n^C received — exiting");
                            std::process::exit(130);
                        }
                    }
                    _ = sigterm.recv() => {
                        eprintln!("\nSIGTERM received — shutting down");
                        cancel.cancel();
                        tokio::time::sleep(std::time::Duration::from_millis(grace_ms)).await;
                        std::process::exit(143);
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = (&cancel, &active, grace_ms);
            loop {
                if tokio::signal::ctrl_c().await.is_err() {
                    return;
                }
                if active.load(Ordering::SeqCst) {
                    if cancel.is_cancelled() {
                        std::process::exit(130);
                    }
                    cancel.cancel();
                } else {
                    std::process::exit(130);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Printed when the chat ends (/exit, Ctrl+D, end of piped input): which
/// session was used, a short usage summary, and how to come back to it.
fn print_exit_summary(agent: &Agent, session_id: &str) {
    let ui = &agent.ui;
    println!();
    println!("{}", ui.paint("1;36", "━━ Session closed ━━"));
    println!(
        "  {}  {}",
        ui.paint("2", "Session "),
        ui.paint("1", session_id)
    );
    if let Ok(Some(s)) = agent.store.get_session(session_id) {
        println!(
            "  {}  {} turn(s) · {} in / {} out tokens · ${:.4}",
            ui.paint("2", "Usage   "),
            s.turn,
            s.input_tokens,
            s.output_tokens,
            s.cost_usd
        );
        println!("  {}  {}", ui.paint("2", "Repo    "), s.repo_root);
        if !s.prompt.trim().is_empty() {
            println!(
                "  {}  {}",
                ui.paint("2", "Prompt  "),
                engine::truncate_str(&s.prompt.replace('\n', " "), 80)
            );
        }
    }
    println!(
        "  {}  {}",
        ui.paint("2", "Resume  "),
        ui.paint("32", &format!("cavesson chat --session {}", session_id))
    );
}

pub async fn run(root: PathBuf, opts: ChatOptions) -> Result<i32> {
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let overrides = CliOverrides {
        mode: opts.mode.clone(),
        provider: opts.provider.clone(),
        model: opts.model.clone(),
        base_url: opts.base_url.clone(),
        timeout_ms: opts.timeout,
        max_turns: opts.max_turns,
    };
    let loaded = config::load(&root, &overrides)?;
    let cfg = loaded.config;
    observe::init(&root, &cfg);

    let interactive =
        std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && !opts.json;
    let interactive_cfg = cfg.interactive.clone();
    let session_max_turns = opts.max_turns.unwrap_or(cfg.max_turns);
    let approver =
        engine::pick_chat_approver(cfg.mode, opts.approve_pending, interactive, opts.json);

    let mut agent = Agent::build(
        &root,
        cfg,
        approver,
        CancellationToken::new(),
        Ui::terminal(opts.json),
    )
    .await?;

    let mut session_id = agent.open_chat_session(
        opts.session.as_deref(),
        opts.continue_last,
        session_max_turns,
    )?;

    // OSC 7501: the REPL session is open and waiting for input (Herdr).
    agent.announce_idle();

    let active = Arc::new(AtomicBool::new(false));
    spawn_chat_signal_handler(
        agent.cancel.clone(),
        active.clone(),
        agent.config.timeouts.cancel_grace_ms,
    );

    if agent.ui.json {
        println!(
            "{}",
            json!({
                "event": "chat.started",
                "session_id": session_id,
                "mode": agent.config.mode.to_string(),
                "provider": agent.router.primary().kind(),
                "model": agent.router.primary().model(),
                "interactive": interactive,
            })
        );
    } else if interactive {
        println!(
            "cavesson chat · session {} · mode {} · {}:{} · {}",
            session_id,
            agent.config.mode,
            agent.router.primary().kind(),
            agent.router.primary().model(),
            root.display()
        );
        println!("Enter sends · Ctrl+J inserts a newline · /help for commands · Ctrl+C cancels the current turn · Ctrl+D exits");
    }

    let history_file = history_path(&interactive_cfg, &root);
    let mut editor: Option<DefaultEditor> = if interactive {
        match build_editor(&interactive_cfg, &history_file) {
            Ok(e) => Some(e),
            Err(e) => {
                eprintln!(
                    "warning: line editor unavailable ({}); falling back to plain stdin",
                    e
                );
                None
            }
        }
    } else {
        None
    };

    loop {
        let input = if let Some(ed) = editor.as_mut() {
            read_tty_line(ed, &interactive_cfg, &agent.redactor)
        } else {
            read_pipe_line().await
        };
        let text = match input {
            InputResult::Eof => break,
            InputResult::Interrupted => {
                if interactive {
                    println!();
                }
                continue;
            }
            InputResult::Line(t) => t,
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }

        if !trimmed.contains('\n') {
            if let Some(cmd) = engine::parse_slash(trimmed) {
                match engine::handle_slash(
                    cmd,
                    &mut agent,
                    &mut session_id,
                    &opts,
                    interactive,
                    &root,
                    session_max_turns,
                ) {
                    Ok(SlashAction::Continue) => continue,
                    Ok(SlashAction::Exit) => break,
                    Err(e) => {
                        // A failing slash command must never kill the REPL.
                        eprintln!("error: {}", e);
                        if agent.ui.json {
                            println!(
                                "{}",
                                json!({"event": "chat.command_failed", "error": e.to_string()})
                            );
                        }
                        continue;
                    }
                }
            }
        }

        engine::run_episode(
            &agent,
            &session_id,
            &text,
            &opts,
            &active,
            agent.config.interactive.show_usage_footer,
        )
        .await;
    }

    if let Some(ed) = editor.as_mut() {
        save_history(ed, &history_file);
    }
    // OSC 7501: the REPL is done; remove cavesson from the agents list.
    agent.status.clear();
    agent.close_chat_session(&session_id)?;
    if agent.ui.json {
        println!(
            "{}",
            json!({"event": "chat.finished", "session_id": session_id, "exit_code": EXIT_OK})
        );
    } else {
        print_exit_summary(&agent, &session_id);
    }
    Ok(EXIT_OK)
}
