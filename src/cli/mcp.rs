//! `cavesson mcp list|add|remove|test` commands.
use cavesson::config::{self, CliOverrides};
use cavesson::error::{HarnessError, EXIT_OK};
use cavesson::security::SecretRedactor;
use std::path::Path;

use cavesson::mcp;
use std::sync::Arc;


use super::*;

/// `cavesson mcp ...` — manage the MCP server allowlist.
pub(crate) async fn cmd_mcp(root: &Path, command: McpCmd) -> cavesson::error::Result<i32> {
    let loaded = config::load(root, &CliOverrides::default())?;
    let cfg = loaded.config;
    match command {
        McpCmd::List => {
            if cfg.mcp.servers.is_empty() {
                println!("no MCP servers configured (allowlist is empty)");
            } else {
                for s in &cfg.mcp.servers {
                    println!(
                        "{:<20} {:<6} {:<30} timeout={}ms args={:?} env_allowlist={:?}",
                        s.name,
                        s.transport,
                        s.command,
                        s.timeout_ms,
                        s.args,
                        s.env_allowlist
                    );
                }
            }
            Ok(EXIT_OK)
        }
        McpCmd::Add {
            name,
            command,
            args,
            timeout_ms,
        } => {
            let path =
                mcp::add_server_to_config(root, &name, &command, &args, timeout_ms)?;
            println!(
                "added MCP server '{}' to allowlist ({})",
                name,
                path.display()
            );
            Ok(EXIT_OK)
        }
        McpCmd::Remove { name } => {
            let removed = mcp::remove_server_from_config(root, &name)?;
            if removed {
                println!("removed MCP server '{}' from allowlist", name);
                Ok(EXIT_OK)
            } else {
                Err(HarnessError::Usage(format!(
                    "MCP server '{}' not found in config",
                    name
                )))
            }
        }
        McpCmd::Test { name } => {
            let srv = cfg
                .mcp
                .servers
                .iter()
                .find(|s| s.name == name)
                .ok_or_else(|| HarnessError::security("MCP_NOT_ALLOWLISTED", format!("MCP server '{}' is not in the allowlist; add it with `cavesson mcp add`", name)))?
                .clone();
            let redactor = Arc::new(SecretRedactor::new());
            let mut client = mcp::McpClient::connect(&srv, redactor).await?;
            let tools = client.list_tools().await?;
            println!("✓ {} (stdio) healthy · {} tools", name, tools.len());
            for t in &tools {
                println!(
                    "  - {} {}",
                    t.name,
                    t.description.chars().take(80).collect::<String>()
                );
            }
            client.shutdown().await;
            Ok(EXIT_OK)
        }
    }
}
