//! External MCP servers over stdio (PRD §4.3, §6): allowlisted servers only,
//! sanitized environment, per-request timeouts, and process-group kill so no
//! orphan processes survive a timeout or cancellation.

use crate::config::McpServerConfig;
use crate::error::{HarnessError, Result};
use crate::security::{is_sensitive_env_key, SecretRedactor};
use crate::tools::ToolSpec;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

pub struct McpClient {
    pub name: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
    timeout: Duration,
    redactor: Arc<SecretRedactor>,
    #[cfg(unix)]
    pid: Option<u32>,
    pub server_info: Value,
}

#[derive(Debug, Clone)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl McpClient {
    /// Spawn an allowlisted server and perform the MCP initialize handshake.
    pub async fn connect(cfg: &McpServerConfig, redactor: Arc<SecretRedactor>) -> Result<Self> {
        let envs = sanitized_mcp_env(&cfg.env_allowlist);
        let mut cmd = Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear()
            .kill_on_drop(true);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = cmd.spawn().map_err(|e| {
            HarnessError::Fatal(format!(
                "failed to spawn MCP server '{}' ({}): {}",
                cfg.name, cfg.command, e
            ))
        })?;
        // The process-group kill path below is unix-only; keep the pid out of
        // the struct on other platforms to avoid an unused-field warning.
        #[cfg(unix)]
        let pid = child.id();
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| HarnessError::Fatal("mcp stdin unavailable".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| HarnessError::Fatal("mcp stdout unavailable".into()))?;
        let mut client = Self {
            name: cfg.name.clone(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            timeout: Duration::from_millis(cfg.timeout_ms.max(100)),
            redactor,
            #[cfg(unix)]
            pid,
            server_info: Value::Null,
        };
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": env!("CARGO_PKG_NAME"), "version": env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        client.server_info = init;
        client
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok(client)
    }

    async fn send(&mut self, msg: &Value) -> Result<()> {
        let mut line = serde_json::to_string(msg)?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| HarnessError::Fatal(format!("mcp write failed: {}", e)))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| HarnessError::Fatal(format!("mcp flush failed: {}", e)))?;
        Ok(())
    }

    pub async fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.send(&msg).await
    }

    /// Send a request and wait for the matching response id (with timeout).
    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send(&msg).await?;

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout_at(deadline, self.stdout.read_line(&mut line)).await;
            match read {
                Err(_) => {
                    self.kill().await;
                    return Err(HarnessError::Fatal(format!(
                        "MCP_TIMEOUT: server '{}' did not answer `{}` within {:?}",
                        self.name, method, self.timeout
                    )));
                }
                Ok(Err(e)) => {
                    self.kill().await;
                    return Err(HarnessError::Fatal(format!("mcp read failed: {}", e)));
                }
                Ok(Ok(0)) => {
                    return Err(HarnessError::Fatal(format!(
                        "MCP server '{}' closed the connection during `{}`",
                        self.name, method
                    )));
                }
                Ok(Ok(_)) => {}
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                // Servers may log to stdout; ignore non-JSON noise.
                continue;
            };
            if v.get("id").and_then(|i| i.as_i64()) != Some(id) {
                continue; // notification or unrelated response
            }
            if let Some(err) = v.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown MCP error");
                return Err(HarnessError::Tool(format!(
                    "MCP error from '{}': {}",
                    self.name, msg
                )));
            }
            let redacted = self
                .redactor
                .redact_json(&v.get("result").cloned().unwrap_or(Value::Null));
            return Ok(redacted);
        }
    }

    pub async fn list_tools(&mut self) -> Result<Vec<McpToolInfo>> {
        let res = self.request("tools/list", json!({})).await?;
        let mut out = Vec::new();
        for t in res
            .get("tools")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default()
        {
            out.push(McpToolInfo {
                name: t
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string(),
                description: t
                    .get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or("")
                    .to_string(),
                input_schema: t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
            });
        }
        Ok(out)
    }

    pub async fn call_tool(&mut self, tool: &str, arguments: Value) -> Result<Value> {
        self.request("tools/call", json!({"name": tool, "arguments": arguments}))
            .await
    }

    async fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid {
            unsafe {
                libc::killpg(pid as i32, libc::SIGTERM);
            }
            if tokio::time::timeout(Duration::from_millis(800), self.child.wait())
                .await
                .is_err()
            {
                unsafe {
                    libc::killpg(pid as i32, libc::SIGKILL);
                }
                let _ = self.child.kill().await;
            }
            let _ = self.child.wait().await;
            return;
        }
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }

    pub async fn shutdown(mut self) {
        self.kill().await;
    }
}

/// Only pass environment variables explicitly listed in `env_allowlist`, never
/// harness secrets.
pub fn sanitized_mcp_env(allowlist: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for key in allowlist {
        if is_sensitive_env_key(key) {
            continue;
        }
        if let Ok(v) = std::env::var(key) {
            out.push((key.clone(), v));
        }
    }
    // Minimal runtime variables for the child to function (no secrets).
    for k in ["PATH", "HOME", "SYSTEMROOT", "TMPDIR", "TEMP"] {
        if let Ok(v) = std::env::var(k) {
            if !out.iter().any(|(ek, _)| ek == k) {
                out.push((k.to_string(), v));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Hub: all configured MCP servers + namespaced tool routing
// ---------------------------------------------------------------------------

pub struct McpHub {
    clients: HashMap<String, Arc<Mutex<McpClient>>>,
    /// namespaced tool name -> (server, original tool name)
    routes: HashMap<String, (String, String)>,
    pub warnings: Vec<String>,
}

impl McpHub {
    pub async fn empty() -> Self {
        Self {
            clients: HashMap::new(),
            routes: HashMap::new(),
            warnings: Vec::new(),
        }
    }

    /// Connect all allowlisted servers. Servers that fail to start are skipped
    /// with a warning so the agent can still run.
    pub async fn connect_all(servers: &[McpServerConfig], redactor: Arc<SecretRedactor>) -> Self {
        let mut hub = Self::empty().await;
        for cfg in servers {
            match McpClient::connect(cfg, redactor.clone()).await {
                Ok(mut client) => match client.list_tools().await {
                    Ok(tools) => {
                        for t in tools {
                            let ns = format!("mcp__{}__{}", cfg.name, t.name);
                            hub.routes.insert(ns, (cfg.name.clone(), t.name));
                        }
                        hub.clients
                            .insert(cfg.name.clone(), Arc::new(Mutex::new(client)));
                    }
                    Err(e) => {
                        hub.warnings
                            .push(format!("mcp '{}': tools/list failed: {}", cfg.name, e));
                        client.shutdown().await;
                    }
                },
                Err(e) => hub.warnings.push(format!("mcp '{}': {}", cfg.name, e)),
            }
        }
        hub
    }

    pub fn tool_specs(&self) -> Vec<ToolSpec> {
        self.routes
            .keys()
            .map(|name| ToolSpec {
                name: name.clone(),
                description: format!("External MCP tool {}", name),
                parameters: json!({"type": "object", "additionalProperties": true}),
            })
            .collect()
    }

    pub async fn call(&self, namespaced: &str, args: Value) -> Result<String> {
        let (server, tool) = self
            .routes
            .get(namespaced)
            .ok_or_else(|| HarnessError::Tool(format!("unknown MCP tool {}", namespaced)))?;
        let client = self.clients.get(server).ok_or_else(|| {
            HarnessError::Fatal(format!("MCP server '{}' is not connected", server))
        })?;
        let mut guard = client.lock().await;
        let res = guard.call_tool(tool, args).await?;
        Ok(serde_json::to_string_pretty(&res)?)
    }

    pub async fn shutdown_all(&mut self) {
        for (_, c) in self.clients.drain() {
            if let Ok(client) = Arc::try_unwrap(c) {
                client.into_inner().shutdown().await;
            }
        }
        self.routes.clear();
    }
}

// ---------------------------------------------------------------------------
// Config editing for `cavesson mcp add/remove`
// ---------------------------------------------------------------------------

/// Add a server entry to the repo config (allowlist). Returns the config path.
pub fn add_server_to_config(
    repo_root: &Path,
    name: &str,
    command: &str,
    args: &[String],
    timeout_ms: u64,
) -> Result<std::path::PathBuf> {
    if name.trim().is_empty() || command.trim().is_empty() {
        return Err(HarnessError::Usage(
            "server name and command must not be empty".into(),
        ));
    }
    let path = crate::config::repo_config_path(repo_root);
    let mut doc = read_config_doc(&path)?;
    let servers = ensure_servers_array(&mut doc);
    let mut new_server = serde_json::Map::new();
    new_server.insert("name".into(), json!(name));
    new_server.insert("transport".into(), json!("stdio"));
    new_server.insert("command".into(), json!(command));
    new_server.insert("args".into(), json!(args));
    new_server.insert("timeout_ms".into(), json!(timeout_ms));
    // replace existing entry with the same name, else push
    let mut replaced = false;
    if let Some(arr) = servers.as_array_mut() {
        for item in arr.iter_mut() {
            if item.get("name").and_then(|n| n.as_str()) == Some(name) {
                *item = Value::Object(new_server.clone());
                replaced = true;
                break;
            }
        }
        if !replaced {
            arr.push(Value::Object(new_server));
        }
    }
    write_config_doc(&path, &doc)?;
    Ok(path)
}

pub fn remove_server_from_config(repo_root: &Path, name: &str) -> Result<bool> {
    let path = crate::config::repo_config_path(repo_root);
    if !path.exists() {
        return Ok(false);
    }
    let mut doc = read_config_doc(&path)?;
    let mut removed = false;
    if let Some(arr) = ensure_servers_array(&mut doc).as_array_mut() {
        let before = arr.len();
        arr.retain(|s| s.get("name").and_then(|n| n.as_str()) != Some(name));
        removed = arr.len() != before;
    }
    if removed {
        write_config_doc(&path, &doc)?;
    }
    Ok(removed)
}

fn read_config_doc(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(json!({}));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| HarnessError::Config(format!("cannot read {}: {}", path.display(), e)))?;
    let v: toml::Value = toml::from_str(&text)
        .map_err(|e| HarnessError::Config(format!("invalid TOML in {}: {}", path.display(), e)))?;
    serde_json::to_value(v)
        .map_err(|e| HarnessError::Config(format!("cannot convert config: {}", e)))
}

fn ensure_servers_array(doc: &mut Value) -> &mut Value {
    if !doc.is_object() {
        *doc = json!({});
    }
    let obj = doc.as_object_mut().unwrap();
    let mcp = obj.entry("mcp").or_insert_with(|| json!({"servers": []}));
    if !mcp.is_object() {
        *mcp = json!({"servers": []});
    }
    let mcp_obj = mcp.as_object_mut().unwrap();
    mcp_obj.entry("servers").or_insert_with(|| json!([]));
    mcp_obj.get_mut("servers").unwrap()
}

fn write_config_doc(path: &Path, doc: &Value) -> Result<()> {
    let toml_v: toml::Value = serde_json::from_value(doc.clone())
        .map_err(|e| HarnessError::Config(format!("cannot convert config to TOML: {}", e)))?;
    let text = toml::to_string_pretty(&toml_v)
        .map_err(|e| HarnessError::Config(format!("cannot serialize config: {}", e)))?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(path, text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_remove_server_in_config() {
        let td = tempfile::tempdir().unwrap();
        let p =
            add_server_to_config(td.path(), "mock", "python3", &["srv.py".into()], 5000).unwrap();
        assert!(p.exists());
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("mock"));
        assert!(text.contains("python3"));
        let cfg = crate::config::load(td.path(), &Default::default()).unwrap();
        assert_eq!(cfg.config.mcp.servers.len(), 1);
        assert!(remove_server_from_config(td.path(), "mock").unwrap());
        let cfg = crate::config::load(td.path(), &Default::default()).unwrap();
        assert!(cfg.config.mcp.servers.is_empty());
    }

    #[test]
    fn env_allowlist_filters_secrets() {
        std::env::set_var("MCP_TEST_TOKEN", "supersecret-token-value");
        std::env::set_var("MCP_TEST_SAFE", "ok");
        let envs = sanitized_mcp_env(&["MCP_TEST_TOKEN".into(), "MCP_TEST_SAFE".into()]);
        assert!(envs.iter().any(|(k, _)| k == "MCP_TEST_SAFE"));
        assert!(!envs.iter().any(|(k, _)| k == "MCP_TEST_TOKEN"));
        assert!(!envs.iter().any(|(k, _)| k == "AGENT_API_KEY"));
    }
}
