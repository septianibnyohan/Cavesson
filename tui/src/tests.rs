//! Unit tests for the TUI (rendered with ratatui's `TestBackend`).

use crate::app::{Action, App, Item};
use crate::input::Input;
use crate::text::wrap;
use cavesson::engine::{ApprovalChoice, EngineInfo, HistoryItem, UiEvent};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;

fn key(c: KeyCode) -> KeyEvent {
    KeyEvent::new(c, KeyModifiers::NONE)
}
fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}
fn type_str(app: &mut App, s: &str) {
    for c in s.chars() {
        app.on_key(key(KeyCode::Char(c)));
    }
}
fn info(sid: &str) -> EngineInfo {
    EngineInfo {
        session_id: sid.into(),
        mode: "yolo".into(),
        provider: "mock".into(),
        model: "mock-1".into(),
        repo_root: "/tmp/demo".into(),
        busy: false,
        turns: 1,
        max_turns: 8,
        input_tokens: 10,
        output_tokens: 5,
        cost_usd: 0.0,
    }
}
fn screen(app: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| app.draw(f)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn wrap_breaks_words_and_keeps_blank_lines() {
    assert_eq!(wrap("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
    assert_eq!(wrap("a\n\nb", 10), vec!["a", "", "b"]);
    assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
    assert_eq!(wrap("  indented", 20), vec!["  indented"]);
    assert_eq!(wrap("日本語日本語", 6), vec!["日本語", "日本語"]);
}

#[test]
fn input_edits_and_moves_between_lines() {
    let mut i = Input::default();
    i.insert_str("hello\nworld");
    assert_eq!(i.line_info(), (1, 2));
    assert!(i.move_line(true));
    assert_eq!(i.line_info().0, 0);
    assert!(!i.move_line(true), "already on the first line");
    i.end();
    i.insert('!');
    assert_eq!(i.text(), "hello!\nworld");
    i.delete_word_back();
    assert_eq!(i.text(), "\nworld");
    i.set("héllo");
    i.backspace();
    assert_eq!(i.text(), "héll");
}

#[test]
fn enter_submits_and_ctrl_j_adds_a_newline() {
    let mut app = App::new();
    type_str(&mut app, "line1");
    app.on_key(ctrl('j'));
    type_str(&mut app, "line2");
    assert_eq!(app.input.text(), "line1\nline2");
    assert_eq!(
        app.on_key(key(KeyCode::Enter)),
        Action::Submit("line1\nline2".into())
    );
    assert!(app.input.is_empty());
    // backslash continues the line
    type_str(&mut app, "a\\");
    assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
    assert_eq!(app.input.text(), "a\n");
    // empty input never submits
    app.input.take();
    assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
}

#[test]
fn busy_blocks_submit_and_esc_cancels() {
    let mut app = App::new();
    app.busy = true;
    type_str(&mut app, "hi");
    assert_eq!(app.on_key(key(KeyCode::Enter)), Action::None);
    assert_eq!(app.on_key(key(KeyCode::Esc)), Action::Cancel);
    assert_eq!(app.on_key(ctrl('c')), Action::Cancel);
}

#[test]
fn ctrl_c_clears_then_quits_and_ctrl_d_quits_on_empty() {
    let mut app = App::new();
    type_str(&mut app, "abc");
    assert_eq!(app.on_key(ctrl('c')), Action::None);
    assert!(app.input.is_empty());
    assert_eq!(app.on_key(ctrl('c')), Action::Quit);
    assert_eq!(app.on_key(ctrl('d')), Action::Quit);
}

#[test]
fn approval_dialog_captures_keys() {
    let mut app = App::new();
    app.on_ui(UiEvent::Approval {
        id: 7,
        tool: "run_command".into(),
        summary: "run_command: `ls`".into(),
        mode: "safe".into(),
        ambiguous: false,
    });
    assert_eq!(app.on_key(key(KeyCode::Char('x'))), Action::None);
    assert!(app.input.is_empty(), "typing is ignored while asking");
    let s = screen(&app, 80, 20);
    assert!(s.contains("approval required"), "{}", s);
    assert!(s.contains("run_command"), "{}", s);
    assert_eq!(
        app.on_key(key(KeyCode::Char('a'))),
        Action::Resolve(7, ApprovalChoice::Always)
    );
    assert!(app.approval.is_none());
}

#[test]
fn events_build_a_readable_conversation() {
    let mut app = App::new();
    assert!(app.on_ui(UiEvent::Session {
        info: info("ses_1")
    }));
    assert!(!app.on_ui(UiEvent::Session {
        info: info("ses_1")
    }));
    assert!(app.on_ui(UiEvent::Session {
        info: info("ses_2")
    }));
    app.on_ui(UiEvent::EpisodeStarted { prompt: "p".into() });
    app.on_ui(UiEvent::ToolStarted {
        name: "read_file".into(),
        summary: "src/lib.rs".into(),
    });
    app.on_ui(UiEvent::ToolFinished {
        name: "read_file".into(),
        ok: true,
        ms: 12,
        detail: String::new(),
    });
    app.on_ui(UiEvent::ToolStarted {
        name: "read_file".into(),
        summary: "../x".into(),
    });
    app.on_ui(UiEvent::ToolFinished {
        name: "read_file".into(),
        ok: false,
        ms: 1,
        detail: "path escapes repo_root".into(),
    });
    app.on_ui(UiEvent::Delta {
        text: "# Title\nSome **bold** and `code`.\n".into(),
    });
    app.on_ui(UiEvent::Delta {
        text: "- item\n```rust\nlet x = 1;\n```".into(),
    });
    app.on_ui(UiEvent::EndText);
    app.on_ui(UiEvent::EpisodeFinished {
        status: "completed".into(),
        exit_code: 0,
        turns: 2,
        final_answer: Some("Some **bold** and `code`.".into()),
        usage: Default::default(),
    });
    // streamed text must not be duplicated by the final answer
    let assistants = app
        .items
        .iter()
        .filter(|i| matches!(i, Item::Assistant(_)))
        .count();
    assert_eq!(assistants, 1);
    let s = screen(&app, 70, 24);
    for needle in [
        "ses_2",
        "yolo",
        "read_file",
        "✓ ok · 12 ms",
        "✗ path escapes repo_root",
        "Title",
        "• item",
        "let x = 1;",
        "message",
    ] {
        assert!(s.contains(needle), "missing {:?} in:\n{}", needle, s);
    }
    assert!(!s.contains("**"), "bold markers are consumed:\n{}", s);
}

#[test]
fn final_answer_is_shown_when_nothing_streamed() {
    let mut app = App::new();
    app.on_ui(UiEvent::EpisodeStarted { prompt: "p".into() });
    app.on_ui(UiEvent::EpisodeFinished {
        status: "completed".into(),
        exit_code: 0,
        turns: 1,
        final_answer: Some("the answer".into()),
        usage: Default::default(),
    });
    assert!(screen(&app, 60, 12).contains("the answer"));
}

#[test]
fn scrolling_keeps_a_bottom_anchor_and_shows_indicator() {
    let mut app = App::new();
    for i in 0..60 {
        app.on_ui(UiEvent::Log {
            message: format!("line number {}", i),
        });
    }
    let s = screen(&app, 60, 14);
    assert!(s.contains("line number 59"), "{}", s);
    app.on_key(key(KeyCode::PageUp));
    let s = screen(&app, 60, 14);
    assert!(!s.contains("line number 59"), "{}", s);
    assert!(s.contains("more"), "{}", s);
    app.on_key(key(KeyCode::PageDown));
    assert_eq!(app.scroll, 0);
}

#[test]
fn slash_completion_hint_and_tab() {
    let mut app = App::new();
    type_str(&mut app, "/se");
    let s = screen(&app, 100, 12);
    assert!(s.contains("/session") && s.contains("/sessions"), "{}", s);
    app.on_key(key(KeyCode::Tab));
    assert_eq!(app.input.text(), "/session");
}

#[test]
fn history_navigation_restores_draft() {
    let mut app = App::new();
    type_str(&mut app, "first");
    app.on_key(key(KeyCode::Enter));
    type_str(&mut app, "draft");
    app.on_key(key(KeyCode::Up));
    assert_eq!(app.input.text(), "first");
    app.on_key(key(KeyCode::Down));
    assert_eq!(app.input.text(), "draft");
}

#[test]
fn renders_in_tiny_and_wide_terminals_without_panicking() {
    let mut app = App::new();
    app.on_ui(UiEvent::Session {
        info: info("ses_x"),
    });
    type_str(
        &mut app,
        "some long input that wraps around the narrow terminal width",
    );
    app.on_ui(UiEvent::Delta {
        text: "word ".repeat(80),
    });
    for (w, h) in [(1, 1), (10, 4), (20, 6), (40, 10), (200, 60)] {
        let _ = screen(&app, w, h);
    }
}

#[test]
fn history_loads_user_assistant_and_tools() {
    let mut app = App::new();
    app.load_history(vec![
        HistoryItem {
            role: "user".into(),
            text: "hello".into(),
        },
        HistoryItem {
            role: "tool_call".into(),
            text: "read_file  a.txt".into(),
        },
        HistoryItem {
            role: "assistant".into(),
            text: "hi there".into(),
        },
    ]);
    let s = screen(&app, 60, 14);
    assert!(
        s.contains("❯ hello") && s.contains("read_file") && s.contains("hi there"),
        "{}",
        s
    );
}

#[test]
fn demo_screenshot_contains_the_conversation_and_the_approval_dialog() {
    let ansi = crate::screenshot::demo_ansi(100, 26);
    let plain: String = ansi
        .split("\x1b[")
        .map(|chunk| match chunk.find('m') {
            Some(i) => &chunk[i + 1..],
            None => chunk,
        })
        .collect();
    assert!(plain.contains("cavesson"), "{}", plain);
    assert!(plain.contains(crate::screenshot::DEMO_PROMPT), "{}", plain);
    assert!(plain.contains("approval required"), "{}", plain);
    assert!(plain.contains("list_dir"), "{}", plain);
    assert!(plain.contains("[y] approve"), "{}", plain);
    // one line per row, each styled
    assert_eq!(plain.lines().count(), 26);
}
