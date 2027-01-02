//! Cavesson full-screen terminal UI, built on [`cavesson::engine::Engine`].
//!
//! * `Enter` sends · `Ctrl+J` / `Alt+Enter` / `\`+`Enter` insert a newline
//! * `PgUp`/`PgDn`/mouse wheel scroll · `Esc` / `Ctrl+C` cancel the running turn
//! * `Ctrl+D` (or `Ctrl+C` while idle) quits · `Tab` completes `/commands`
//! * tool approvals pop up as a dialog: `y` once · `a` always · `n` deny
//!
//! Layout of the crate:
//!
//! | module   | role                                                    |
//! |----------|---------------------------------------------------------|
//! | `app`    | state machine: engine events + keys → state and actions |
//! | `view`   | rendering of the state with ratatui                     |
//! | `input`  | multi-line text box                                     |
//! | `text`   | wrapping, clipping, inline markdown                     |
//! | `theme`  | colours                                                 |
//! | `runner` | terminal setup and the event loop                       |

pub mod app;
pub mod input;
pub mod runner;
pub mod screenshot;
pub mod text;
pub mod theme;
pub mod view;

#[cfg(test)]
mod tests;

pub use runner::run;
