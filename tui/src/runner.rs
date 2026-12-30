//! Terminal setup and the event loop that connects [`App`] to the engine.

use crate::app::{Action, App};
use cavesson::agent::EventSink;
use cavesson::chat::ChatOptions;
use cavesson::engine::{Engine, UiEvent};
use cavesson::error::{HarnessError, Result};
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event,
};
use ratatui::crossterm::execute;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

enum Msg {
    Term(Event),
    Ui(UiEvent),
}

/// Restores the terminal on drop (also when the loop returns early).
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<(ratatui::DefaultTerminal, Self)> {
        let terminal = ratatui::try_init()?;
        let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste);
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = execute!(
                std::io::stdout(),
                DisableMouseCapture,
                DisableBracketedPaste
            );
            prev(info);
        }));
        Ok((terminal, TerminalGuard))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        );
        ratatui::restore();
    }
}

/// Run the full-screen UI until the user quits. Returns the process exit code.
pub async fn run(root: PathBuf, opts: ChatOptions) -> Result<i32> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(HarnessError::Usage(
            "`cavesson tui` needs an interactive terminal; use `cavesson chat` for pipes/scripts"
                .into(),
        ));
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
    let sink: EventSink = {
        let tx = tx.clone();
        Arc::new(move |ev| {
            let _ = tx.send(Msg::Ui(ev));
        })
    };
    // Config / provider errors are reported on the normal screen.
    let engine = Engine::start(root, opts, sink).await?;

    {
        let (mut terminal, _guard) = TerminalGuard::enter()?;
        let stop = Arc::new(AtomicBool::new(false));
        let reader = {
            let (tx, stop) = (tx.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match event::poll(Duration::from_millis(100)) {
                        Ok(true) => match event::read() {
                            Ok(ev) => {
                                if tx.send(Msg::Term(ev)).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        },
                        Ok(false) => {}
                        Err(_) => break,
                    }
                }
            })
        };

        let mut app = App::new();
        let mut ticker = tokio::time::interval(Duration::from_millis(100));
        let mut quit = false;
        while !quit {
            terminal.draw(|f| app.draw(f))?;
            let mut batch = Vec::new();
            tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => batch.push(m),
                    None => break,
                },
                _ = ticker.tick() => app.tick(),
            }
            while let Ok(m) = rx.try_recv() {
                batch.push(m);
            }
            for m in batch {
                match m {
                    Msg::Ui(ev) => {
                        if matches!(ev, UiEvent::ExitRequested) {
                            quit = true;
                        }
                        if app.on_ui(ev) {
                            app.load_history(engine.history());
                        }
                    }
                    Msg::Term(Event::Key(k)) => match app.on_key(k) {
                        Action::Submit(t) => engine.submit(t),
                        Action::Cancel => engine.cancel(),
                        Action::Resolve(id, c) => {
                            engine.resolve_approval(id, c);
                        }
                        Action::Quit => quit = true,
                        Action::None => {}
                    },
                    Msg::Term(Event::Paste(s)) => app.on_paste(&s),
                    Msg::Term(Event::Mouse(m)) => app.on_mouse(m),
                    Msg::Term(_) => {}
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        let _ = reader.join();
    } // terminal restored here
    let summary = engine.close().await;
    println!("{}", summary);
    Ok(cavesson::error::EXIT_OK)
}
