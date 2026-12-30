//! Cavesson desktop GUI (Tauri). A thin shell around [`cavesson::engine::Engine`]:
//! the webview in `ui/` renders the [`UiEvent`] stream and calls the commands
//! below. All agent logic, sessions, approvals and slash commands are shared
//! with `cavesson chat` and `cavesson tui`.
//!
//! ```text
//! cavesson-gui [PATH] [--session ID] [--continue] [--mode safe|trusted|yolo]
//!              [--provider P] [--model M] [--base-url U] [--max-turns N] [--approve-pending]
//! ```

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use cavesson::agent::EventSink;
use cavesson::engine::{parse_launch_args, ApprovalChoice, Boot, Engine};
use std::sync::Arc;
use tauri::{Emitter, Manager, RunEvent, State};

/// Name of the webview event carrying every `UiEvent` (JSON, tagged by `type`).
const EVENT: &str = "cavesson-event";

/// Either a running engine or the reason it could not start (shown in the UI).
struct Gui {
    engine: Result<Arc<Engine>, String>,
}

impl Gui {
    fn engine(&self) -> Result<&Arc<Engine>, String> {
        self.engine.as_ref().map_err(|e| e.clone())
    }
}

#[tauri::command]
fn boot(gui: State<'_, Gui>) -> Result<Boot, String> {
    Ok(gui.engine()?.boot())
}

/// Send a prompt or a `/command`. Progress arrives as `cavesson-event`s.
#[tauri::command]
fn submit(gui: State<'_, Gui>, text: String) -> Result<(), String> {
    gui.engine()?.submit(text);
    Ok(())
}

#[tauri::command]
fn cancel(gui: State<'_, Gui>) -> Result<(), String> {
    gui.engine()?.cancel();
    Ok(())
}

/// Answer an approval dialog. `choice` is `approve`, `always` or `deny`.
#[tauri::command]
fn approve(gui: State<'_, Gui>, id: u64, choice: String) -> Result<bool, String> {
    let choice = ApprovalChoice::parse(&choice).ok_or_else(|| format!("unknown choice `{}`", choice))?;
    Ok(gui.engine()?.resolve_approval(id, choice))
}

#[tauri::command]
fn quit(app: tauri::AppHandle) {
    app.exit(0);
}

fn main() {
    let app = tauri::Builder::default()
        .setup(|app| {
            let handle = app.handle().clone();
            let sink: EventSink = Arc::new(move |ev| {
                let _ = handle.emit(EVENT, ev);
            });
            let cwd = std::env::current_dir().unwrap_or_default();
            let engine = match parse_launch_args(std::env::args().skip(1), cwd) {
                Ok((root, opts)) => {
                    tauri::async_runtime::block_on(Engine::start(root, opts, sink))
                        .map_err(|e| e.to_string())
                }
                Err(e) => Err(e),
            };
            if let Err(e) = &engine {
                eprintln!("cavesson-gui: {}", e);
            }
            app.manage(Gui { engine });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![boot, submit, cancel, approve, quit])
        .build(tauri::generate_context!())
        .expect("failed to build the Cavesson window");

    app.run(|handle, event| {
        if let RunEvent::Exit = event {
            if let Some(gui) = handle.try_state::<Gui>() {
                if let Ok(engine) = gui.engine() {
                    let summary = tauri::async_runtime::block_on(engine.close());
                    println!("{}", summary);
                }
            }
        }
    });
}
