//! Deterministic TUI screenshots (README / docs — no terminal required).
//!
//! [`demo_ansi`] builds a realistic [`App`] state, draws it on ratatui's
//! `TestBackend` and returns the screen as ANSI text: one line per row, SGR
//! styled (the same cells a real terminal would receive).  The README picture
//! `assets/demo/cavesson-tui.png` is produced from this by
//! `scripts/record-demo.py`.

use crate::app::{App, Item, ToolState};
use cavesson::engine::{EngineInfo, UiEvent};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;

/// The prompt shown in the demo screenshot.
pub const DEMO_PROMPT: &str = "make greet() print the name it was given";

/// The scripted demo conversation, rendered at `width` x `height` cells.
pub fn demo_ansi(width: u16, height: u16) -> String {
    ansi(&demo_app(), width, height)
}

/// Render any [`App`] to ANSI text (rows separated by `\n`).
pub fn ansi(app: &App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test backend");
    term.draw(|f| app.draw(f)).expect("draw");
    let buf = term.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..height {
        let mut cur: Option<(Color, Color, Modifier)> = None;
        for x in 0..width {
            let cell = &buf[(x, y)];
            let want = (cell.fg, cell.bg, cell.modifier);
            if cur != Some(want) {
                out.push_str(&sgr(cell.fg, cell.bg, cell.modifier));
                cur = Some(want);
            }
            out.push_str(cell.symbol());
        }
        if cur.is_some() {
            out.push_str("\x1b[0m");
        }
        out.push('\n');
    }
    out
}

fn sgr(fg: Color, bg: Color, m: Modifier) -> String {
    let mut codes: Vec<String> = vec!["0".into()];
    if m.contains(Modifier::BOLD) {
        codes.push("1".into());
    }
    if m.contains(Modifier::DIM) {
        codes.push("2".into());
    }
    if m.contains(Modifier::ITALIC) {
        codes.push("3".into());
    }
    if m.contains(Modifier::UNDERLINED) {
        codes.push("4".into());
    }
    if m.contains(Modifier::REVERSED) {
        codes.push("7".into());
    }
    push_color(&mut codes, fg, false);
    push_color(&mut codes, bg, true);
    format!("\x1b[{}m", codes.join(";"))
}

fn push_color(out: &mut Vec<String>, c: Color, bg: bool) {
    let lead = if bg { 48 } else { 38 };
    match c {
        Color::Rgb(r, g, b) => out.push(format!("{};2;{};{};{}", lead, r, g, b)),
        Color::Indexed(n) => out.push(format!("{};5;{}", lead, n)),
        Color::Reset => {}
        other => {
            if let Some(n) = named(&other) {
                out.push(format!("{};5;{}", lead, n));
            }
        }
    }
}

fn named(c: &Color) -> Option<u8> {
    Some(match c {
        Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 8,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        Color::White => 15,
        _ => return None,
    })
}

/// A conversation mid-episode, with the approval dialog open.
fn demo_app() -> App {
    let mut app = App::new();
    app.info = Some(EngineInfo {
        session_id: "ses_5f3c9a1d7e2b".into(),
        mode: "safe".into(),
        provider: "mock".into(),
        model: "deepseek-flash".into(),
        repo_root: "/home/you/demo-repo".into(),
        busy: true,
        turns: 3,
        max_turns: 8,
        input_tokens: 1153,
        output_tokens: 82,
        cost_usd: 0.0,
    });
    app.items.push(Item::User(DEMO_PROMPT.to_string()));
    app.items.push(Item::Assistant(
        "Let me see what is in the project first.".into(),
    ));
    app.items.push(Item::Tool {
        name: "list_dir".into(),
        summary: ".".into(),
        state: ToolState::Ok(2),
    });
    app.items.push(Item::Assistant(
        "`main.rs` greets without the name it was given. Reading it in full:".into(),
    ));
    app.items.push(Item::Tool {
        name: "read_file".into(),
        summary: "main.rs".into(),
        state: ToolState::Ok(3),
    });
    app.items.push(Item::Assistant(
        "`greet()` ignores its argument \u{2014} it should print the name.".into(),
    ));
    app.items.push(Item::Tool {
        name: "apply_patch".into(),
        summary: "modify main.rs".into(),
        state: ToolState::Running,
    });
    app.on_ui(UiEvent::Approval {
        id: 1,
        tool: "apply_patch".into(),
        summary: concat!(
            "modify main.rs\n",
            "--- a/main.rs\n",
            "+++ b/main.rs\n",
            "@@ -6,3 +6,3 @@\n",
            " fn greet(name: &str) {\n",
            "-    println!(\"hello\");\n",
            "+    println!(\"hello, {name}\");\n",
            " }\n"
        )
        .into(),
        mode: "safe".into(),
        ambiguous: false,
    });
    app.busy = true;
    app.turn = Some((3, 8));
    app.tick = 3;
    app
}
