//! Palette and font helpers for the FLTK GUI (dark theme, same colours as the
//! previous web UI).

use fltk::enums::{Color, Font};

pub const BG: Color = Color::from_u32(0x0a0f15);
pub const PANEL: Color = Color::from_u32(0x111922);
pub const PANEL2: Color = Color::from_u32(0x172230);
pub const LINE: Color = Color::from_u32(0x223042);
pub const TEXT: Color = Color::from_u32(0xe6edf3);
pub const MUTED: Color = Color::from_u32(0x7d8da1);
pub const ACCENT: Color = Color::from_u32(0xf2a93b);
pub const ACCENT_INK: Color = Color::from_u32(0x1a1203);
pub const OK: Color = Color::from_u32(0x3fb950);
pub const WARN: Color = Color::from_u32(0xe3b341);
pub const BAD: Color = Color::from_u32(0xf85149);
pub const CODE: Color = Color::from_u32(0xb4c88c);

/// Error box background: 10% of BAD mixed into BG.
pub const ERROR_BG: Color = Color::from_rgb(0x22, 0x16, 0x1a);
/// Error box border: 45% of BAD mixed into BG.
pub const ERROR_LINE: Color = Color::from_rgb(0x74, 0x2a, 0x2c);
/// Tool card "failed" border: 55% of WARN mixed into bg.
pub const FAIL_LINE: Color = Color::from_rgb(0x7c, 0x6a, 0x2c);

pub const BODY: Font = Font::Helvetica;
pub const BODY_BOLD: Font = Font::HelveticaBold;
pub const BODY_ITALIC: Font = Font::HelveticaItalic;
pub const MONO: Font = Font::Courier;
pub const MONO_BOLD: Font = Font::CourierBold;
