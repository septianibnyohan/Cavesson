//! Command-line interface: subcommand types, dispatch helpers and handlers.
//!
//! [`main`] only parses arguments and routes [`Commands`] variants to the
//! `cmd_*` functions defined in the submodules below.

pub mod chat;
pub mod config_cmds;
mod mcp;
mod replay;
mod run;
mod session;
mod shared;
mod tui;
mod types;
mod wizard;

pub(crate) use chat::cmd_chat;
pub(crate) use config_cmds::cmd_config;
pub(crate) use mcp::cmd_mcp;
pub(crate) use replay::cmd_replay;
pub(crate) use run::{cmd_resume, cmd_run};
pub(crate) use session::cmd_sessions;
pub(crate) use shared::{parse_duration, pick_approver, print_outcome, spawn_signal_handler};
pub(crate) use tui::{launch_tui, repo_root, store_path};
pub(crate) use types::{Cli, Commands, ConfigCmd, McpCmd, SessionsCmd};
pub(crate) use wizard::run_config_wizard;
