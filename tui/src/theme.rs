//! Colours and base styles.

use ratatui::style::{Color, Style};

pub const ACCENT: Color = Color::Rgb(242, 169, 59); // brand amber
pub const OK: Color = Color::Green;
pub const WARN: Color = Color::Yellow;
pub const BAD: Color = Color::Red;
pub const DIM: Color = Color::DarkGray;
pub const CODE: Color = Color::Rgb(180, 200, 140);

pub fn dim() -> Style {
    Style::new().fg(DIM)
}
