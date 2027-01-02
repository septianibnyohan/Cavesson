//! Print the demo TUI screen as ANSI text (used by `scripts/record-demo.py`).
//!
//! ```text
//! cargo run --quiet --example screenshot -- [COLS ROWS]
//! ```

fn main() {
    let mut args = std::env::args().skip(1);
    let cols: u16 = args.next().and_then(|v| v.parse().ok()).unwrap_or(100);
    let rows: u16 = args.next().and_then(|v| v.parse().ok()).unwrap_or(30);
    print!("{}", cavesson_tui::screenshot::demo_ansi(cols, rows));
}
