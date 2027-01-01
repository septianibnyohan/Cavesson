//! The one chat machine every front-end runs on: [`ChatOptions`], slash-command
//! parsing and execution, episode execution, approvals and the SQLite-backed
//! session all live in this module tree, so the line REPL (`cavesson chat`, see
//! the `interactive`-feature REPL module), the full-screen TUI (`cavesson tui`) and the desktop GUI
//! (`gui/`, FLTK) behave identically and a session can be resumed in any of them.
//!
//! Module layout (same pattern as the `agent` and `cli` modules):
//! - [`events`]: the wire vocabulary ([`UiEvent`], [`EngineInfo`], [`HistoryItem`]);
//! - [`commands`]: shared options/approvers, slash commands, launch parsing;
//! - [`episode`]: the single `run_episode` path shared by every front-end;
//! - [`driver`]: [`Engine`] for TUI/GUI plus [`Boot`] for first screens.

pub mod commands;
pub mod driver;
pub mod episode;
pub mod events;

pub use commands::{
    parse_launch_args, parse_slash, handle_slash, truncate_str, ApprovalChoice, ChatOptions,
    SessionApprover, SlashAction, SlashCommand, SLASH_COMMANDS,
};
pub use episode::run_episode;

// Only the `interactive` REPL consumes this re-export; the engine itself
// calls the definition directly in `commands`.
#[cfg(feature = "interactive")]
pub(crate) use commands::pick_chat_approver;
pub use driver::{Boot, Engine};
pub use events::{EngineInfo, HistoryItem, UiEvent};
