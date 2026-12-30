//! Cavesson desktop GUI (FLTK). A thin native shell around
//! [`cavesson::engine::Engine`]: all agent logic, sessions, approvals and
//! slash commands are shared with `cavesson chat` and `cavesson tui`.
//!
//! ```text
//! cavesson-gui [PATH] [--session ID] [--continue] [--mode safe|trusted|yolo]
//!              [--provider P] [--model M] [--base-url U] [--max-turns N] [--approve-pending]
//! ```
//!
//! Windows release builds are linked as a GUI-subsystem binary so double-clicking
//! `cavesson-gui.exe` does not open a console window; fatal launch errors are shown
//! in a dialog (`show_fatal`). Debug builds keep the console for `eprintln!`.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod chat;
mod markdown;
mod sessions;
mod theme;

use cavesson::agent::EventSink;
use cavesson::engine::{parse_launch_args, ApprovalChoice, Boot, Engine, EngineInfo, UiEvent};
use cavesson::store::SessionRecord;
use chat::{ChatView};
use fltk::button::Button;
use fltk::enums::{Align, CallbackTrigger, Color, Event, FrameType, Key, Shortcut};
use fltk::frame::Frame;
use fltk::group::Flex;
use fltk::image::PngImage;
use fltk::prelude::*;
use fltk::text::{TextBuffer, TextDisplay, TextEditor, WrapMode};
use fltk::window::Window;
use fltk::app;
use sessions::{SessionList, SessionRow};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use theme::{ACCENT, ACCENT_INK, BAD, BG, CODE, MUTED, OK, PANEL, PANEL2, TEXT, WARN};

// ---------------------------------------------------------------------------
// Messages from worker threads / callbacks into the UI loop
// ---------------------------------------------------------------------------

enum Msg {
    Ui(UiEvent),
    SessionClick(String),
    Approval(ApprovalChoice),
}

// ---------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------

struct ApprovalUi {
    win: Window,
    tool: Frame,
    mode: Frame,
    warn: Frame,
    summary: TextDisplay,
    approve: Button,
    always: Button,
    deny: Button,
    layout: Flex,
}

#[allow(dead_code)]
struct App {
    rt: tokio::runtime::Runtime,
    engine: Result<Arc<Engine>, String>,
    win: Window,
    chat: ChatView,
    list: SessionList,
    input: TextEditor,
    action: Button,
    new_btn: Button,
    copy_btn: Button,
    session_lbl: Frame,
    mode_lbl: Frame,
    model_lbl: Frame,
    repo_lbl: Frame,
    usage_lbl: Frame,
    busy_lbl: Frame,
    approval: ApprovalUi,

    info: Option<EngineInfo>,
    busy: bool,
    commands: Vec<(String, String)>,
    sent: Vec<String>,
    sent_idx: Option<usize>,
    draft: String,
    approval_id: Option<u64>,
    approval_tool: String,
    turn: Option<(u32, u32)>,
    closing: bool,
}

// ---------------------------------------------------------------------------
// Small widget helpers
// ---------------------------------------------------------------------------

fn frame_label(text: &str, color: Color, size: i32, bold: bool, align: Align) -> Frame {
    let mut f = Frame::default();
    f.set_frame(FrameType::NoBox);
    f.set_label(text);
    f.set_label_color(color);
    f.set_label_size(size);
    f.set_label_font(if bold {
        theme::BODY_BOLD
    } else {
        theme::BODY
    });
    f.set_align(align);
    f
}

fn style_button(b: &mut Button, bg: Color, fg: Color, bold: bool) {
    b.set_frame(FrameType::RFlatBox);
    b.set_color(bg);
    b.set_label_color(fg);
    b.set_label_size(14);
    b.set_label_font(if bold {
        theme::BODY_BOLD
    } else {
        theme::BODY
    });
    b.clear_visible_focus();
    b.set_align(Align::Center | Align::Inside);
}

// ---------------------------------------------------------------------------
// State updates
// ---------------------------------------------------------------------------

fn update_busy_label(a: &App) {
    let text = if a.busy {
        match a.turn {
            Some((t, m)) => format!("● working · turn {}/{}", t, m),
            None => "● working".to_string(),
        }
    } else {
        String::new()
    };
    let mut lbl = a.busy_lbl.clone();
    lbl.set_label(&text);
    lbl.redraw();
}

fn set_busy_widgets(a: &mut App, busy: bool) {
    a.busy = busy;
    if busy {
        a.action.set_label("Stop");
        a.action.set_color(BAD);
        a.action.set_label_color(Color::White);
        a.new_btn.deactivate();
        a.list.set_locked(true);
    } else {
        a.action.set_label("Send");
        a.action.set_color(ACCENT);
        a.action.set_label_color(ACCENT_INK);
        a.new_btn.activate();
        a.list.set_locked(false);
        a.turn = None;
    }
    {
        let mut action = a.action.clone();
        action.redraw();
    }
    update_busy_label(a);
}

fn apply_info(app: &Rc<RefCell<App>>, info: EngineInfo) {
    let mut a = app.borrow_mut();
    a.session_lbl.set_label(&info.session_id);
    a.mode_lbl.set_label(&format!(" {} ", info.mode));
    let mode_col = match info.mode.as_str() {
        "safe" => OK,
        "trusted" => WARN,
        "yolo" => BAD,
        _ => MUTED,
    };
    a.mode_lbl.set_label_color(mode_col);
    a.model_lbl.set_label(&format!(" {}:{} ", info.provider, info.model));
    a.usage_lbl.set_label(&format!(
        "{} turn(s) · {} in / {} out tokens · ${:.4}",
        info.turns, info.input_tokens, info.output_tokens, info.cost_usd
    ));
    a.repo_lbl.set_label(&info.repo_root);
    a.repo_lbl.set_tooltip(&info.repo_root);
    let repo_name = info
        .repo_root
        .split('/')
        .filter(|s| !s.is_empty())
        .last()
        .unwrap_or("")
        .to_string();
    a.win.set_label(&format!("Cavesson — {}", repo_name));
    let busy = info.busy;
    a.info = Some(info);
    set_busy_widgets(&mut a, busy);
}

fn render_sessions(app: &Rc<RefCell<App>>, sessions: &[SessionRecord], active: Option<String>) {
    let rows: Vec<SessionRow> = sessions
        .iter()
        .map(|s| {
            let title = s
                .prompt
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let title = if title.is_empty() {
                "(empty session)".to_string()
            } else {
                title
            };
            let short = s.session_id.trim_start_matches("ses_").to_string();
            let date: String = s.updated_at.chars().take(10).collect();
            let mut meta = format!("{} · {} turn(s)", short, s.turn);
            if !date.is_empty() {
                meta.push_str(&format!(" · {}", date));
            }
            SessionRow {
                id: s.session_id.clone(),
                title,
                meta,
            }
        })
        .collect();
    let list = app.borrow().list.clone();
    list.set_rows(rows, active);
}

fn load_history(chat: &ChatView, history: &[cavesson::engine::HistoryItem]) {
    chat.clear();
    for h in history {
        match h.role.as_str() {
            "user" => chat.push_user(&h.text),
            "assistant" => chat.push_assistant(&h.text),
            "tool_call" => {
                let (name, rest) = h.text.split_once("  ").unwrap_or((h.text.as_str(), ""));
                chat.push_tool_done(name, rest);
            }
            _ => chat.push_notice(&h.text),
        }
    }
}

fn apply_boot(app: &Rc<RefCell<App>>, boot: Boot) {
    let chat = app.borrow().chat.clone();
    chat.set_commands(boot.commands.clone());
    {
        let mut a = app.borrow_mut();
        a.commands = boot.commands;
    }
    let active = boot.info.session_id.clone();
    apply_info(app, boot.info);
    render_sessions(app, &boot.sessions, Some(active));
    load_history(&chat, &boot.history);
}

fn reload(app: &Rc<RefCell<App>>) {
    let boot = {
        let a = app.borrow();
        match &a.engine {
            Ok(e) => e.boot(),
            Err(_) => return,
        }
    };
    apply_boot(app, boot);
}

fn refresh_sessions(app: &Rc<RefCell<App>>) {
    let data = {
        let a = app.borrow();
        match &a.engine {
            Ok(e) => Some((e.sessions(), a.info.as_ref().map(|i| i.session_id.clone()))),
            Err(_) => None,
        }
    };
    if let Some((sessions, active)) = data {
        render_sessions(app, &sessions, active);
    }
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn submit(app: &Rc<RefCell<App>>, text: &str) {
    let text = text.trim().to_string();
    if text.is_empty() {
        return;
    }
    let mut a = app.borrow_mut();
    if a.busy {
        a.chat
            .push_notice("The agent is busy — press Esc to stop it first.");
        return;
    }
    if a.sent.last().map(|s| s != &text).unwrap_or(true) {
        a.sent.push(text.clone());
    }
    a.sent_idx = None;
    a.chat.push_user(&text);
    match &a.engine {
        Ok(engine) => engine.submit(text),
        Err(e) => {
            let e = e.clone();
            a.chat.push_error(&e);
        }
    }
}

fn cancel(app: &Rc<RefCell<App>>) {
    let a = app.borrow();
    if let Ok(engine) = &a.engine {
        engine.cancel();
    }
}

fn action_click(app: &Rc<RefCell<App>>) {
    let (busy, ed) = {
        let a = app.borrow();
        (a.busy, a.input.clone())
    };
    if busy {
        cancel(app);
    } else {
        submit_from_editor(app, &ed);
    }
}

fn set_editor_text(ed: &mut TextEditor, text: &str) {
    if let Some(mut buf) = ed.buffer() {
        buf.set_text(text);
    }
    ed.set_insert_position(text.len() as i32);
}

fn submit_from_editor(app: &Rc<RefCell<App>>, ed: &TextEditor) {
    let text = ed.buffer().map(|b| b.text()).unwrap_or_default();
    if text.trim().is_empty() {
        return;
    }
    {
        let a = app.borrow();
        let mut ed = a.input.clone();
        set_editor_text(&mut ed, "");
        a.chat.menu_hide();
    }
    submit(app, &text);
}

fn pick_menu(chat: &ChatView, ed: &mut TextEditor) {
    if let Some(cmd) = chat.menu_pick() {
        set_editor_text(ed, &cmd);
        let _ = ed.take_focus();
    }
}

fn answer(app: &Rc<RefCell<App>>, choice: ApprovalChoice) {
    let (id, tool, engine) = {
        let mut a = app.borrow_mut();
        let Some(id) = a.approval_id.take() else {
            return;
        };
        let tool = a.approval_tool.clone();
        a.approval.win.hide();
        (id, tool, a.engine.clone())
    };
    let label = match choice {
        ApprovalChoice::Approve => "approved",
        ApprovalChoice::Always => "always allowed",
        ApprovalChoice::Deny => "denied",
    };
    {
        let a = app.borrow();
        a.chat.push_notice(&format!("{} · {}", label, tool));
    }
    if let Ok(engine) = engine {
        let _ = engine.resolve_approval(id, choice);
    }
    let mut ed = app.borrow().input.clone();
    let _ = ed.take_focus();
}

fn show_approval(
    app: &Rc<RefCell<App>>,
    id: u64,
    tool: &str,
    summary: &str,
    mode: &str,
    ambiguous: bool,
) {
    let mut a = app.borrow_mut();
    a.approval_id = Some(id);
    a.approval_tool = tool.to_string();
    a.approval.tool.set_label(tool);
    a.approval.mode.set_label(&format!("mode: {}", mode));
    a.approval.warn.set_label(if ambiguous {
        "⚠ This call was interrupted earlier — it may already have run."
    } else {
        ""
    });
    if let Some(buf) = a.approval.summary.buffer() {
        let mut buf = buf;
        buf.set_text(summary);
    }
    let x = a.win.x() + (a.win.w() - a.approval.win.w()) / 2;
    let y = a.win.y() + (a.win.h() - a.approval.win.h()) / 2;
    a.approval.win.set_pos(x.max(0), y.max(0));
    a.approval.layout.layout();
    a.approval.win.show();
    a.approval.win.make_modal(true);
    {
        let mut btn = a.approval.approve.clone();
        let _ = btn.take_focus();
    }
}

fn close_and_quit(app: &Rc<RefCell<App>>) {
    let summary = {
        let mut a = app.borrow_mut();
        if a.closing {
            return;
        }
        a.closing = true;
        match &a.engine {
            Ok(engine) => {
                let rt = &a.rt;
                Some(rt.block_on(engine.close()))
            }
            Err(_) => None,
        }
    };
    if let Some(s) = summary {
        println!("{}", s);
    }
    app::quit();
}

fn copy_session(app: &Rc<RefCell<App>>) {
    let (sid, mut btn) = {
        let a = app.borrow();
        (
            a.info
                .as_ref()
                .map(|i| i.session_id.clone())
                .unwrap_or_default(),
            a.copy_btn.clone(),
        )
    };
    if sid.is_empty() {
        return;
    }
    app::copy(&sid);
    btn.set_label("✓");
    app::add_timeout3(1.2, move |_| {
        btn.set_label("⧉");
    });
}

// ---------------------------------------------------------------------------
// Engine events
// ---------------------------------------------------------------------------

fn on_event(app: &Rc<RefCell<App>>, ev: UiEvent) {
    match ev {
        UiEvent::Log { message } => {
            let a = app.borrow();
            a.chat.end_stream();
            a.chat.push_notice(&message);
        }
        UiEvent::Delta { text } => {
            let a = app.borrow();
            a.chat.stream_delta(&text);
        }
        UiEvent::EndText => {
            let a = app.borrow();
            a.chat.end_stream();
        }
        UiEvent::Turn { turn, max_turns } => {
            let mut a = app.borrow_mut();
            a.turn = Some((turn, max_turns));
            update_busy_label(&a);
        }
        UiEvent::ToolStarted { name, summary } => {
            let a = app.borrow();
            a.chat.end_stream();
            a.chat.push_tool(&name, &summary);
        }
        UiEvent::ToolFinished {
            name,
            ok,
            ms,
            detail,
        } => {
            let a = app.borrow();
            a.chat.finish_tool(&name, ok, ms, &detail);
        }
        UiEvent::Metrics { .. } => {}
        UiEvent::Failed { code, message } => {
            let a = app.borrow();
            a.chat.end_stream();
            a.chat
                .push_error(&format!("Stopped (exit {}): {}", code, message));
        }
        UiEvent::Cancelled => {
            let a = app.borrow();
            a.chat.end_stream();
            a.chat.push_notice("■ Turn cancelled");
        }
        UiEvent::Session { info } => {
            let changed = {
                let a = app.borrow();
                a.info
                    .as_ref()
                    .map(|i| i.session_id != info.session_id)
                    .unwrap_or(true)
            };
            let first = changed && app.borrow().info.is_some();
            apply_info(app, info);
            if first {
                reload(app);
            }
        }
        UiEvent::EpisodeStarted { .. } => {
            let mut a = app.borrow_mut();
            a.chat.end_stream();
            a.chat.episode_started();
            set_busy_widgets(&mut a, true);
        }
        UiEvent::EpisodeFinished {
            status,
            turns,
            final_answer,
            ..
        } => {
            {
                let a = app.borrow();
                a.chat.end_stream();
                if let Some(ans) = final_answer {
                    if !a.chat.streamed_this_episode() && !ans.trim().is_empty() {
                        a.chat.push_assistant(&ans);
                    }
                }
                if status == "completed" {
                    a.chat.push_divider(&format!("done · {} turn(s)", turns));
                }
                a.chat.settle_running_tools();
            }
            {
                let mut a = app.borrow_mut();
                set_busy_widgets(&mut a, false);
            }
            refresh_sessions(app);
        }
        UiEvent::Approval {
            id,
            tool,
            summary,
            mode,
            ambiguous,
        } => show_approval(app, id, &tool, &summary, &mode, ambiguous),
        UiEvent::ExitRequested => close_and_quit(app),
    }
}

// ---------------------------------------------------------------------------
// UI construction
// ---------------------------------------------------------------------------

fn build_approval_ui() -> ApprovalUi {
    let mut win = Window::default()
        .with_size(620, 400)
        .with_label("Approval required");
    win.set_color(PANEL);
    win.make_modal(true);

    let mut layout = Flex::default_fill().column();
    layout.set_pad(8);
    layout.set_margins(22, 18, 22, 18);

    let title = frame_label(
        "Approval required",
        TEXT,
        17,
        true,
        Align::Left | Align::Inside,
    );
    layout.fixed(&title, 28);

    let mut meta = Flex::default().row();
    meta.set_pad(14);
    let tool = frame_label("", ACCENT, 15, true, Align::Left | Align::Inside);
    let mode = frame_label("", MUTED, 12, false, Align::Left | Align::Inside);
    meta.fixed(&tool, 260);
    meta.end();
    layout.fixed(&meta, 26);

    let warn = frame_label("", WARN, 12, false, Align::Left | Align::Inside);
    layout.fixed(&warn, 22);

    let mut summary = TextDisplay::default();
    summary.set_frame(FrameType::FlatBox);
    summary.set_color(BG);
    summary.set_text_color(CODE);
    summary.set_text_font(theme::MONO);
    summary.set_text_size(13);
    summary.set_cursor_color(CODE);
    summary.wrap_mode(WrapMode::AtBounds, 6);
    summary.set_scrollbar_size(10);
    let buf = TextBuffer::default();
    summary.set_buffer(buf);

    let mut btns = Flex::default().row();
    btns.set_pad(10);
    let mut approve = Button::default().with_label("Yes, run it");
    style_button(&mut approve, OK, Color::White, true);
    let mut always = Button::default().with_label("Always allow");
    style_button(&mut always, PANEL2, WARN, false);
    let mut deny = Button::default().with_label("No, deny");
    style_button(&mut deny, PANEL2, BAD, false);
    btns.fixed(&always, 130);
    btns.fixed(&deny, 96);
    btns.end();
    layout.fixed(&btns, 40);

    layout.end();
    win.end();

    ApprovalUi {
        win,
        tool,
        mode,
        warn,
        summary,
        approve,
        always,
        deny,
        layout,
    }
}

fn show_fatal(_fltk_app: &app::App, err: &str) {
    let mut win = Window::default()
        .with_size(700, 240)
        .with_label("Cavesson could not start");
    win.set_color(BG);
    let mut col = Flex::default_fill().column();
    col.set_pad(12);
    col.set_margins(24, 24, 24, 24);
    let head = frame_label(
        "Cavesson could not start",
        BAD,
        18,
        true,
        Align::Left | Align::Inside,
    );
    col.fixed(&head, 28);
    let _msg = frame_label(err, TEXT, 14, false, Align::Left | Align::Inside | Align::Wrap);
    let mut quit = Button::default().with_label("Quit");
    style_button(&mut quit, ACCENT, ACCENT_INK, true);
    quit.set_callback(|_| app::quit());
    col.fixed(&quit, 36);
    col.end();
    win.end();
    win.show();
}

fn main() {
    let fltk_app = app::App::default();
    let (tx, rx) = app::channel::<Msg>();

    // ---- engine ----------------------------------------------------------
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");
    let sink_tx = tx;
    let sink: EventSink = Arc::new(move |ev: UiEvent| {
        sink_tx.send(Msg::Ui(ev));
    });
    let cwd = std::env::current_dir().unwrap_or_default();
    let engine: Result<Arc<Engine>, String> = match parse_launch_args(std::env::args().skip(1), cwd)
    {
        Ok((root, opts)) => match rt.block_on(Engine::start(root, opts, sink)) {
            Ok(e) => Ok(e),
            Err(e) => Err(e.to_string()),
        },
        Err(e) => Err(e),
    };
    if let Err(e) = &engine {
        eprintln!("cavesson-gui: {}", e);
        show_fatal(&fltk_app, e);
        let _ = fltk_app.run();
        return;
    }

    // ---- widgets ---------------------------------------------------------
    let mut win = Window::default().with_size(1120, 780).with_label("Cavesson");
    win.set_color(BG);
    if let Ok(icon) = PngImage::from_data(include_bytes!("../icons/32x32.png")) {
        win.set_icon(Some(icon));
    }

    let mut root = Flex::default_fill().row();
    root.set_pad(0);
    root.set_margins(0, 0, 0, 0);

    // ---- sidebar ---------------------------------------------------------
    let mut side = Flex::default().column();
    side.set_pad(10);
    side.set_margins(12, 12, 12, 12);
    side.set_color(PANEL);

    let mut brand = Flex::default().row();
    brand.set_pad(8);
    let mut icon_frame = Frame::default();
    if let Ok(icon) = PngImage::from_data(include_bytes!("../icons/32x32.png")) {
        icon_frame.set_image(Some(icon));
    }
    brand.fixed(&icon_frame, 32);
    let _brand_lbl = frame_label(
        "cavesson",
        TEXT,
        17,
        true,
        Align::Left | Align::Inside,
    );
    brand.end();
    side.fixed(&brand, 38);

    let mut new_btn = Button::default().with_label("+ New session");
    style_button(&mut new_btn, ACCENT, ACCENT_INK, true);
    side.fixed(&new_btn, 36);

    let sec_lbl = frame_label("SESSIONS", MUTED, 11, true, Align::Left | Align::Inside);
    side.fixed(&sec_lbl, 20);

    let list = SessionList::new(0, 0, 10, 10, tx);

    let repo_lbl = frame_label("", MUTED, 12, false, Align::Left | Align::Inside);
    side.fixed(&repo_lbl, 22);
    side.end();
    root.fixed(&side, 264);

    // ---- main column -----------------------------------------------------
    let mut main_col = Flex::default().column();
    main_col.set_pad(0);
    main_col.set_margins(0, 0, 0, 0);

    // topbar
    let mut top = Flex::default().row();
    top.set_pad(8);
    top.set_margins(18, 9, 18, 9);
    top.set_color(PANEL);
    top.set_frame(FrameType::FlatBox);
    let sess_prefix = frame_label("session", MUTED, 12, false, Align::Left | Align::Center);
    top.fixed(&sess_prefix, 52);
    let mut session_lbl = frame_label("–", TEXT, 14, false, Align::Left | Align::Inside);
    session_lbl.set_label_font(theme::MONO);
    let mut copy_btn = Button::default().with_label("⧉");
    style_button(&mut copy_btn, PANEL2, MUTED, false);
    copy_btn.set_tooltip("Copy session id");
    top.fixed(&copy_btn, 30);
    let mut mode_lbl = frame_label(" – ", MUTED, 12, true, Align::Center | Align::Inside);
    mode_lbl.set_frame(FrameType::RFlatBox);
    mode_lbl.set_color(PANEL2);
    top.fixed(&mode_lbl, 88);
    let mut model_lbl = frame_label(" – ", MUTED, 12, false, Align::Center | Align::Inside);
    model_lbl.set_frame(FrameType::RFlatBox);
    model_lbl.set_color(PANEL2);
    top.fixed(&model_lbl, 210);
    top.end();
    main_col.fixed(&top, 46);

    // chat transcript
    let chat = ChatView::new(0, 0, 10, 10);

    // composer
    let mut comp = Flex::default().row();
    comp.set_pad(10);
    comp.set_margins(22, 8, 22, 6);
    let mut input = TextEditor::default();
    input.set_buffer(TextBuffer::default());
    input.set_frame(FrameType::RFlatBox);
    input.set_color(PANEL);
    input.set_text_color(TEXT);
    input.set_text_font(theme::BODY);
    input.set_text_size(15);
    input.set_cursor_color(ACCENT);
    input.set_trigger(CallbackTrigger::Changed);
    input.wrap_mode(WrapMode::AtBounds, 4);
    input.set_tab_nav(false);
    input.set_scrollbar_size(8);
    let mut action = Button::default().with_label("Send");
    style_button(&mut action, ACCENT, ACCENT_INK, true);
    comp.fixed(&action, 86);
    comp.end();
    main_col.fixed(&comp, 80);

    // status bar
    let mut stat = Flex::default().row();
    stat.set_pad(8);
    stat.set_margins(24, 0, 24, 8);
    let busy_lbl = frame_label("", ACCENT, 12, false, Align::Left | Align::Center | Align::Inside);
    let usage_lbl = frame_label("", MUTED, 12, false, Align::Right | Align::Center | Align::Inside);
    stat.fixed(&busy_lbl, 300);
    stat.end();
    main_col.fixed(&stat, 26);

    main_col.end();
    root.end();
    win.resizable(&root);
    win.end();

    // ---- approval dialog -------------------------------------------------
    let approval = build_approval_ui();

    // ---- shared state ----------------------------------------------------
    let app_rc: Rc<RefCell<App>> = Rc::new(RefCell::new(App {
        rt,
        engine,
        win: win.clone(),
        chat: chat.clone(),
        list: list.clone(),
        input: input.clone(),
        action: action.clone(),
        new_btn: new_btn.clone(),
        copy_btn: copy_btn.clone(),
        session_lbl: session_lbl.clone(),
        mode_lbl: mode_lbl.clone(),
        model_lbl: model_lbl.clone(),
        repo_lbl: repo_lbl.clone(),
        usage_lbl: usage_lbl.clone(),
        busy_lbl: busy_lbl.clone(),
        approval,
        info: None,
        busy: false,
        commands: Vec::new(),
        sent: Vec::new(),
        sent_idx: None,
        draft: String::new(),
        approval_id: None,
        approval_tool: String::new(),
        turn: None,
        closing: false,
    }));

    chat.set_input(input.clone());

    // ---- initial boot ----------------------------------------------------
    reload(&app_rc);

    // ---- callbacks -------------------------------------------------------
    {
        let app = app_rc.clone();
        new_btn.set_callback(move |_| submit(&app, "/new"));
    }
    {
        let app = app_rc.clone();
        action.set_callback(move |_| action_click(&app));
    }
    {
        let app = app_rc.clone();
        copy_btn.set_callback(move |_| copy_session(&app));
    }
    {
        let chat_cb = chat.clone();
        input.set_callback(move |ed| {
            let text = ed.buffer().map(|b| b.text()).unwrap_or_default();
            chat_cb.update_menu(&text);
        });
    }
    {
        let chat_key = chat.clone();
        let app_key = app_rc.clone();
        input.super_handle_first(false);
        input.handle(move |w, ev| {
            if ev != Event::KeyDown {
                return false;
            }
            let key = app::event_key();
            let state = app::event_state();
            let shift = state.contains(Shortcut::Shift);
            let ctrl = state.contains(Shortcut::Ctrl) || state.contains(Shortcut::Alt);
            let menu_open = chat_key.menu_open();

            match key {
                Key::Enter => {
                    if shift || ctrl {
                        return false;
                    }
                    if menu_open {
                        let sel = chat_key.menu_selected_cmd();
                        let cur = w
                            .buffer()
                            .map(|b| b.text())
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        if sel.as_deref() != Some(cur.as_str()) {
                            pick_menu(&chat_key, w);
                            return true;
                        }
                        chat_key.menu_hide();
                    }
                    submit_from_editor(&app_key, w);
                    true
                }
                Key::Tab if menu_open => {
                    pick_menu(&chat_key, w);
                    true
                }
                Key::Up => {
                    if menu_open {
                        chat_key.menu_move(-1);
                        return true;
                    }
                    let pos = w.insert_position();
                    if pos != 0 {
                        return false;
                    }
                    let cur = w.buffer().map(|b| b.text()).unwrap_or_default();
                    let prev = {
                        let mut a = app_key.borrow_mut();
                        if a.sent.is_empty() {
                            return false;
                        }
                        match a.sent_idx {
                            None => {
                                a.draft = cur;
                                a.sent_idx = Some(a.sent.len() - 1);
                            }
                            Some(i) => {
                                a.sent_idx = Some(i.saturating_sub(1));
                            }
                        }
                        a.sent[a.sent_idx.unwrap()].clone()
                    };
                    set_editor_text(w, &prev);
                    true
                }
                Key::Down => {
                    if menu_open {
                        chat_key.menu_move(1);
                        return true;
                    }
                    let len = w.buffer().map(|b| b.length()).unwrap_or(0);
                    if w.insert_position() != len {
                        return false;
                    }
                    let next = {
                        let mut a = app_key.borrow_mut();
                        let Some(mut i) = a.sent_idx else {
                            return false;
                        };
                        i += 1;
                        if i >= a.sent.len() {
                            a.sent_idx = None;
                            a.draft.clone()
                        } else {
                            a.sent_idx = Some(i);
                            a.sent[i].clone()
                        }
                    };
                    set_editor_text(w, &next);
                    true
                }
                Key::Escape => {
                    if menu_open {
                        chat_key.menu_hide();
                        return true;
                    }
                    if app_key.borrow().busy {
                        cancel(&app_key);
                        return true;
                    }
                    false
                }
                _ => false,
            }
        });
    }
    {
        // global Escape when focus is not in the composer
        let app_w = app_rc.clone();
        let chat_w = chat.clone();
        win.super_handle_first(false);
        win.handle(move |_, ev| {
            if ev == Event::KeyDown
                && app::event_key() == Key::Escape
                && !chat_w.menu_open()
                && app_w.borrow().busy
            {
                cancel(&app_w);
                return true;
            }
            false
        });
    }
    {
        let app_c = app_rc.clone();
        win.set_callback(move |_| close_and_quit(&app_c));
    }
    {
        // approval dialog buttons
        let tx = tx;
        let a = app_rc.borrow().approval.approve.clone();
        let mut a = a;
        let tx1 = tx;
        a.set_callback(move |_| tx1.send(Msg::Approval(ApprovalChoice::Approve)));
        let mut b = app_rc.borrow().approval.always.clone();
        b.set_callback(move |_| tx.send(Msg::Approval(ApprovalChoice::Always)));
        let mut c = app_rc.borrow().approval.deny.clone();
        let tx3 = tx;
        c.set_callback(move |_| tx3.send(Msg::Approval(ApprovalChoice::Deny)));
    }
    {
        // y / a / n / Esc inside the approval dialog
        let tx = tx;
        let mut dlg = app_rc.borrow().approval.win.clone();
        dlg.super_handle_first(false);
        dlg.handle(move |_, ev| {
            if ev != Event::KeyDown {
                return false;
            }
            match app::event_key() {
                Key::Escape => {
                    tx.send(Msg::Approval(ApprovalChoice::Deny));
                    true
                }
                k if k == Key::from_char('y') || k == Key::from_char('Y') => {
                    tx.send(Msg::Approval(ApprovalChoice::Approve));
                    true
                }
                k if k == Key::from_char('a') || k == Key::from_char('A') => {
                    tx.send(Msg::Approval(ApprovalChoice::Always));
                    true
                }
                k if k == Key::from_char('n') || k == Key::from_char('N') => {
                    tx.send(Msg::Approval(ApprovalChoice::Deny));
                    true
                }
                _ => false,
            }
        });
    }

    win.show();
    win.size_range(780, 480, 0, 0);
    let _ = input.take_focus();

    // ---- event loop ------------------------------------------------------
    while fltk_app.wait() {
        while let Some(msg) = rx.recv() {
            match msg {
                Msg::Ui(ev) => on_event(&app_rc, ev),
                Msg::SessionClick(id) => {
                    if !app_rc.borrow().busy {
                        submit(&app_rc, &format!("/resume {}", id));
                    }
                }
                Msg::Approval(choice) => answer(&app_rc, choice),
            }
        }
    }

    // Closing the window with the title-bar button or /exit: make sure the
    // engine summary is printed even if the loop ended some other way.
    let need_close = {
        let a = app_rc.borrow();
        !a.closing
    };
    if need_close {
        close_and_quit(&app_rc);
    }
}
