//! Built-in tools (PRD §6.1) implementing the `AgentTool` trait.

use crate::config::Config;
use crate::error::{HarnessError, Result};
use crate::patch::{apply_patch_transaction, parse_unified_diff, PatchOptions};
use crate::security::{sanitize_env, SecretRedactor, WorkspaceJail};
use crate::util::{now_millis, truncate_head_tail};
use serde_json::{json, Value};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub struct ToolContext {
    pub jail: WorkspaceJail,
    pub repo_root: PathBuf,
    pub config: Arc<Config>,
    pub redactor: Arc<SecretRedactor>,
    pub cancel: CancellationToken,
}

pub trait AgentTool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// JSON Schema for the tool arguments.
    fn parameters_schema(&self) -> Value;
    fn is_mutating(&self) -> bool;
    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> BoxFuture<'a, Result<String>>;
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

pub struct ToolRegistry {
    tools: Vec<Arc<dyn AgentTool>>,
    mcp: Vec<(String, Value)>, // (namespaced tool name, schema) for external MCP tools
}

impl ToolRegistry {
    pub fn builtin() -> Self {
        let tools: Vec<Arc<dyn AgentTool>> = vec![
            Arc::new(ReadFileTool),
            Arc::new(ListDirTool),
            Arc::new(SearchCodeTool),
            Arc::new(ApplyPatchTool),
            Arc::new(RunCommandTool),
        ];
        Self {
            tools,
            mcp: Vec::new(),
        }
    }

    pub fn register_mcp_tool(&mut self, name: String, schema: Value) {
        self.mcp.push((name, schema));
    }

    pub fn get(&self, name: &str) -> Option<&dyn AgentTool> {
        self.tools
            .iter()
            .find(|t| t.name() == name)
            .map(|t| t.as_ref())
    }

    pub fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name()).collect()
    }

    pub fn is_mutating(&self, name: &str) -> bool {
        self.get(name)
            .map(|t| t.is_mutating())
            .unwrap_or_else(|| name.starts_with("mcp__"))
    }

    pub fn is_read_only(&self, name: &str) -> bool {
        matches!(name, "read_file" | "list_dir" | "search_code")
    }

    /// Tool definitions in a provider-neutral shape.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut out: Vec<ToolSpec> = self
            .tools
            .iter()
            .map(|t| ToolSpec {
                name: t.name().to_string(),
                description: t.description().to_string(),
                parameters: t.parameters_schema(),
            })
            .collect();
        for (name, schema) in &self.mcp {
            out.push(ToolSpec {
                name: name.clone(),
                description: format!("External MCP tool {}", name),
                parameters: schema.clone(),
            });
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

// ---------------------------------------------------------------------------
// read_file
// ---------------------------------------------------------------------------

pub struct ReadFileTool;

impl AgentTool for ReadFileTool {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        "Read a UTF-8 text file inside the repository, optionally a line range."
    }
    fn is_mutating(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Repo-relative file path"},
                "start_line": {"type": "integer", "minimum": 1, "description": "1-based first line (inclusive)"},
                "end_line": {"type": "integer", "minimum": 1, "description": "1-based last line (inclusive)"},
                "max_bytes": {"type": "integer", "minimum": 1}
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }
    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HarnessError::Tool("missing `path`".into()))?;
            let abs = ctx.jail.resolve(path)?;
            if !abs.exists() {
                return Err(HarnessError::Tool(format!("file not found: {}", path)));
            }
            if abs.is_dir() {
                return Err(HarnessError::Tool(format!(
                    "{} is a directory, use list_dir",
                    path
                )));
            }
            let max_bytes = args
                .get("max_bytes")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(ctx.config.tools.max_read_bytes);
            let meta = std::fs::metadata(&abs)?;
            if meta.len() as usize > max_bytes {
                return Err(HarnessError::Tool(format!(
                    "file {} is {} bytes, exceeding max_read_bytes {} (pass a smaller range or raise the limit)",
                    path,
                    meta.len(),
                    max_bytes
                )));
            }
            let bytes = std::fs::read(&abs)?;
            if bytes.contains(&0u8) {
                return Err(HarnessError::Tool(format!(
                    "{} appears to be a binary file",
                    path
                )));
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let lines: Vec<&str> = text.split_inclusive('\n').collect();
            let total = lines.len();
            let start = args
                .get("start_line")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1) as usize;
            let end = args
                .get("end_line")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(total)
                .min(total);
            if start > total {
                return Err(HarnessError::Tool(format!(
                    "start_line {} is beyond end of file ({} lines)",
                    start, total
                )));
            }
            let end = end.max(start);
            let content: String = lines[start - 1..end].concat();
            Ok(serde_json::to_string_pretty(&json!({
                "path": path,
                "start_line": start,
                "end_line": end,
                "total_lines": total,
                "content": content,
            }))?)
        })
    }
}

// ---------------------------------------------------------------------------
// list_dir
// ---------------------------------------------------------------------------

pub struct ListDirTool;

impl AgentTool for ListDirTool {
    fn name(&self) -> &str {
        "list_dir"
    }
    fn description(&self) -> &str {
        "List entries of a directory inside the repository (respects .gitignore)."
    }
    fn is_mutating(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Repo-relative directory (default '.')"},
                "max_depth": {"type": "integer", "minimum": 1, "maximum": 10},
                "max_entries": {"type": "integer", "minimum": 1}
            },
            "additionalProperties": false
        })
    }
    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let abs = ctx.jail.resolve(path)?;
            if !abs.is_dir() {
                return Err(HarnessError::Tool(format!("not a directory: {}", path)));
            }
            let max_depth = args
                .get("max_depth")
                .and_then(|v| v.as_u64())
                .unwrap_or(2)
                .max(1) as usize;
            let max_entries = args
                .get("max_entries")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(ctx.config.tools.max_search_results);

            let mut builder = ignore::WalkBuilder::new(&abs);
            builder
                .max_depth(Some(max_depth))
                .hidden(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .require_git(false)
                .filter_entry(|e| {
                    let name = e.file_name().to_string_lossy();
                    name != ".agent" && name != ".git"
                });
            let mut entries: Vec<Value> = Vec::new();
            let mut truncated = false;
            for dent in builder.build() {
                let Ok(d) = dent else { continue };
                let p = d.path();
                if p == abs {
                    continue;
                }
                if entries.len() >= max_entries {
                    truncated = true;
                    break;
                }
                let meta = d.metadata().ok();
                entries.push(json!({
                    "path": ctx.jail.relative(p),
                    "kind": if d.file_type().map(|t| t.is_dir()).unwrap_or(false) { "dir" } else { "file" },
                    "size": meta.as_ref().map(|m| m.len()).unwrap_or(0),
                }));
            }
            entries.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
            Ok(serde_json::to_string_pretty(&json!({
                "path": path,
                "entries": entries,
                "truncated": truncated,
            }))?)
        })
    }
}

// ---------------------------------------------------------------------------
// search_code
// ---------------------------------------------------------------------------

pub struct SearchCodeTool;

impl AgentTool for SearchCodeTool {
    fn name(&self) -> &str {
        "search_code"
    }
    fn description(&self) -> &str {
        "Search for plain text or a regular expression across repository files."
    }
    fn is_mutating(&self) -> bool {
        false
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "minLength": 1},
                "is_regex": {"type": "boolean"},
                "case_sensitive": {"type": "boolean"},
                "path": {"type": "string"},
                "max_results": {"type": "integer", "minimum": 1}
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }
    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let pattern = args
                .get("pattern")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HarnessError::Tool("missing `pattern`".into()))?;
            let is_regex = args
                .get("is_regex")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let case_sensitive = args
                .get("case_sensitive")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let max_results = args
                .get("max_results")
                .and_then(|v| v.as_u64())
                .map(|v| v as usize)
                .unwrap_or(ctx.config.tools.max_search_results);
            let root = match args.get("path").and_then(|v| v.as_str()) {
                Some(p) => ctx.jail.resolve(p)?,
                None => ctx.repo_root.clone(),
            };
            let re = if is_regex {
                let pat = if case_sensitive {
                    pattern.to_string()
                } else {
                    format!("(?i){}", pattern)
                };
                Some(
                    regex::Regex::new(&pat)
                        .map_err(|e| HarnessError::Tool(format!("invalid regex: {}", e)))?,
                )
            } else {
                None
            };
            let needle = if case_sensitive {
                pattern.to_string()
            } else {
                pattern.to_lowercase()
            };

            let mut matches = Vec::new();
            let mut truncated = false;
            let mut builder = ignore::WalkBuilder::new(&root);
            builder
                .hidden(false)
                .git_ignore(true)
                .git_global(true)
                .git_exclude(true)
                .require_git(false)
                .filter_entry(|e| {
                    let name = e.file_name().to_string_lossy();
                    name != ".agent" && name != ".git" && name != "target" && name != "node_modules"
                });
            'outer: for dent in builder.build() {
                let Ok(d) = dent else { continue };
                if !d.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    continue;
                }
                let meta = d.metadata().ok();
                if meta.map(|m| m.len() > 2 * 1024 * 1024).unwrap_or(false) {
                    continue;
                }
                let Ok(bytes) = std::fs::read(d.path()) else {
                    continue;
                };
                if bytes.contains(&0u8) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                for (i, line) in text.lines().enumerate() {
                    let hit = match &re {
                        Some(r) => r.is_match(line),
                        None => {
                            if case_sensitive {
                                line.contains(&needle)
                            } else {
                                line.to_lowercase().contains(&needle)
                            }
                        }
                    };
                    if hit {
                        if matches.len() >= max_results {
                            truncated = true;
                            break 'outer;
                        }
                        matches.push(json!({
                            "path": ctx.jail.relative(d.path()),
                            "line": i + 1,
                            "text": line.chars().take(400).collect::<String>(),
                        }));
                    }
                }
            }
            Ok(serde_json::to_string_pretty(&json!({
                "pattern": pattern,
                "count": matches.len(),
                "truncated": truncated,
                "matches": matches,
            }))?)
        })
    }
}

// ---------------------------------------------------------------------------
// apply_patch
// ---------------------------------------------------------------------------

pub struct ApplyPatchTool;

impl AgentTool for ApplyPatchTool {
    fn name(&self) -> &str {
        "apply_patch"
    }
    fn description(&self) -> &str {
        "Apply a unified diff across one or more files transactionally (stage, validate, commit or rollback)."
    }
    fn is_mutating(&self) -> bool {
        true
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "diff": {"type": "string", "minLength": 1, "description": "Unified diff (---/+++/@@) relative to repo root"}
            },
            "required": ["diff"],
            "additionalProperties": false
        })
    }
    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let diff = args
                .get("diff")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HarnessError::Tool("missing `diff`".into()))?;
            let staging_root = ctx.repo_root.join(&ctx.config.storage.staging_dir);
            let opts = PatchOptions {
                max_bytes: ctx.config.tools.max_patch_bytes,
                max_files: ctx.config.tools.max_stage_files,
                fail_after_commits: None,
            };
            let outcome = apply_patch_transaction(&ctx.jail, &staging_root, diff, &opts)?;
            Ok(serde_json::to_string_pretty(&json!({
                "ok": true,
                "tx_id": outcome.tx_id,
                "checksum": outcome.checksum,
                "changes": outcome.changes,
            }))?)
        })
    }
}

/// Human-readable preview of which files a diff touches (used in approval prompts).
pub fn describe_patch_targets(diff: &str) -> String {
    match parse_unified_diff(diff) {
        Ok(patches) => {
            let parts: Vec<String> = patches
                .iter()
                .map(|p| {
                    let action = match (&p.old_path, &p.new_path) {
                        (None, _) => "create",
                        (_, None) => "delete",
                        _ => "modify",
                    };
                    format!("{} {}", action, p.target_path().unwrap_or("?"))
                })
                .collect();
            parts.join(", ")
        }
        Err(e) => format!("<invalid patch: {}>", e),
    }
}

// ---------------------------------------------------------------------------
// run_command
// ---------------------------------------------------------------------------

pub struct RunCommandTool;

impl AgentTool for RunCommandTool {
    fn name(&self) -> &str {
        "run_command"
    }
    fn description(&self) -> &str {
        "Run a shell command in the repository root (sandboxed env, timeout, process-group kill)."
    }
    fn is_mutating(&self) -> bool {
        true
    }
    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "minLength": 1},
                "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 3600}
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }
    fn execute<'a>(&'a self, ctx: &'a ToolContext, args: Value) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or_else(|| HarnessError::Tool("missing `command`".into()))?
                .to_string();
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(ctx.config.command.timeout_secs);

            // Denylist is enforced regardless of approval mode.
            if let Some(bad) = ctx
                .config
                .command
                .denylist
                .iter()
                .find(|d| !d.is_empty() && command.contains(d.as_str()))
            {
                return Err(HarnessError::security(
                    "COMMAND_DENIED",
                    format!("command blocked by denylist entry `{}`", bad),
                ));
            }

            let out = run_command_sandboxed(
                &command,
                &ctx.repo_root,
                timeout_secs,
                ctx.config.command.max_output_bytes,
                &ctx.redactor,
                &ctx.cancel,
            )
            .await?;
            Ok(serde_json::to_string_pretty(&out)?)
        })
    }
}

pub async fn run_command_sandboxed(
    command: &str,
    cwd: &std::path::Path,
    timeout_secs: u64,
    max_output_bytes: usize,
    redactor: &SecretRedactor,
    cancel: &CancellationToken,
) -> Result<Value> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let envs = sanitize_env(&[], redactor);
    let mut cmd = {
        #[cfg(unix)]
        {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(command);
            // New process group so we can kill the whole tree.
            unsafe {
                c.pre_exec(|| {
                    libc::setsid();
                    Ok(())
                });
            }
            c
        }
        #[cfg(windows)]
        {
            let mut c = tokio::process::Command::new("powershell");
            c.arg("-NoProfile")
                .arg("-NonInteractive")
                .arg("-Command")
                .arg(command);
            c
        }
        #[cfg(not(any(unix, windows)))]
        {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(command);
            c
        }
    };
    cmd.current_dir(cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in envs {
        cmd.env(k, v);
    }

    let started = now_millis();
    let mut child = cmd
        .spawn()
        .map_err(|e| HarnessError::Fatal(format!("failed to spawn command: {}", e)))?;
    #[cfg(unix)]
    let pid = child.id();

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let reader = tokio::spawn(async move {
        let mut out = Vec::new();
        let mut err = Vec::new();
        if let Some(p) = stdout_pipe.as_mut() {
            let _ = p.read_to_end(&mut out).await;
        }
        if let Some(p) = stderr_pipe.as_mut() {
            let _ = p.read_to_end(&mut err).await;
        }
        (out, err)
    });
    let mut waiter = tokio::spawn(async move { child.wait().await });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    let mut timed_out = false;
    let mut cancelled = false;
    let mut status_code: Option<i32> = None;

    tokio::select! {
        biased;
        _ = cancel.cancelled() => { cancelled = true; }
        _ = tokio::time::sleep_until(deadline) => { timed_out = true; }
        res = &mut waiter => {
            if let Ok(Ok(st)) = res { status_code = st.code(); }
        }
    }

    if cancelled || timed_out {
        // Terminate the whole process group: SIGTERM, then SIGKILL after a grace period.
        #[cfg(unix)]
        if let Some(pid) = pid {
            unsafe {
                libc::killpg(pid as i32, libc::SIGTERM);
            }
        }
        match tokio::time::timeout(Duration::from_millis(1500), &mut waiter).await {
            Ok(res) => {
                if let Ok(Ok(st)) = res {
                    status_code = st.code();
                }
            }
            Err(_) => {
                #[cfg(unix)]
                if let Some(pid) = pid {
                    unsafe {
                        libc::killpg(pid as i32, libc::SIGKILL);
                    }
                }
                if let Ok(Ok(Ok(st))) =
                    tokio::time::timeout(Duration::from_secs(2), &mut waiter).await
                {
                    status_code = st.code();
                }
            }
        }
    }

    let (stdout_buf, stderr_buf) = match tokio::time::timeout(Duration::from_secs(2), reader).await
    {
        Ok(Ok((o, e))) => (o, e),
        _ => (Vec::new(), Vec::new()),
    };

    let duration_ms = (now_millis() - started).max(0) as u64;
    let stdout_raw = String::from_utf8_lossy(&stdout_buf).into_owned();
    let stderr_raw = String::from_utf8_lossy(&stderr_buf).into_owned();
    let (stdout, t1) = truncate_head_tail(&redactor.redact(&stdout_raw), max_output_bytes);
    let (stderr, t2) = truncate_head_tail(&redactor.redact(&stderr_raw), max_output_bytes);

    Ok(json!({
        "exit_code": status_code,
        "stdout": stdout,
        "stderr": stderr,
        "truncated": t1 || t2,
        "duration_ms": duration_ms,
        "timed_out": timed_out,
        "cancelled": cancelled,
        "command": redactor.redact(command),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn ctx(td: &tempfile::TempDir) -> ToolContext {
        let jail = WorkspaceJail::new(td.path()).unwrap();
        ToolContext {
            jail,
            repo_root: std::fs::canonicalize(td.path()).unwrap(),
            config: Arc::new(Config::default()),
            redactor: Arc::new(SecretRedactor::patterns_only()),
            cancel: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn read_file_range_and_limits() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(td.path().join("a.txt"), "l1\nl2\nl3\nl4\n").unwrap();
        let c = ctx(&td);
        let out = ReadFileTool
            .execute(&c, json!({"path": "a.txt", "start_line": 2, "end_line": 3}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["content"], "l2\nl3\n");
        assert_eq!(v["total_lines"], 4);
        let err = ReadFileTool
            .execute(&c, json!({"path": "nope.txt"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    #[tokio::test]
    async fn read_file_rejects_escape() {
        let td = tempfile::tempdir().unwrap();
        let c = ctx(&td);
        let err = ReadFileTool
            .execute(&c, json!({"path": "../../etc/passwd"}))
            .await
            .unwrap_err();
        assert_eq!(err.exit_code(), 5);
    }

    #[tokio::test]
    async fn list_dir_and_search() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join("src")).unwrap();
        std::fs::write(td.path().join("src/a.rs"), "fn apply_discount() {}\n").unwrap();
        std::fs::write(td.path().join("src/b.rs"), "fn other() {}\n").unwrap();
        let c = ctx(&td);
        let out = ListDirTool.execute(&c, json!({})).await.unwrap();
        assert!(out.contains("src/a.rs"));
        let out = SearchCodeTool
            .execute(&c, json!({"pattern": "apply_discount"}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["count"], 1);
        assert_eq!(v["matches"][0]["path"], "src/a.rs");
    }

    #[tokio::test]
    async fn apply_patch_tool_works() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join("src")).unwrap();
        std::fs::write(td.path().join("src/a.rs"), "let x = 1;\n").unwrap();
        let c = ctx(&td);
        let diff = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,1 +1,1 @@\n-let x = 1;\n+let x = 2;\n";
        let out = ApplyPatchTool
            .execute(&c, json!({"diff": diff}))
            .await
            .unwrap();
        assert!(out.contains("\"ok\": true"));
        assert!(std::fs::read_to_string(td.path().join("src/a.rs"))
            .unwrap()
            .contains("2"));
    }

    #[tokio::test]
    async fn run_command_reports_structured_payload() {
        let td = tempfile::tempdir().unwrap();
        let c = ctx(&td);
        let out = RunCommandTool
            .execute(&c, json!({"command": "echo hello && exit 3"}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["exit_code"], 3);
        assert!(v["stdout"].as_str().unwrap().contains("hello"));
        assert_eq!(v["timed_out"], false);
    }

    #[tokio::test]
    async fn run_command_timeout_kills_process_group() {
        let td = tempfile::tempdir().unwrap();
        let c = ctx(&td);
        let out = RunCommandTool
            .execute(&c, json!({"command": "sleep 30", "timeout_secs": 1}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["timed_out"], true);
        assert!(v["duration_ms"].as_u64().unwrap() < 6_000);
    }

    #[tokio::test]
    async fn run_command_output_is_truncated() {
        let td = tempfile::tempdir().unwrap();
        let c = ctx(&td);
        let out =
            run_command_sandboxed("seq 1 20000", &c.repo_root, 30, 512, &c.redactor, &c.cancel)
                .await
                .unwrap();
        assert_eq!(out["truncated"], true);
        assert!(out["stdout"].as_str().unwrap().len() < 1200);
    }

    #[tokio::test]
    async fn run_command_denylist_blocks() {
        let td = tempfile::tempdir().unwrap();
        let c = ctx(&td);
        let err = RunCommandTool
            .execute(&c, json!({"command": "rm -rf / --no-preserve-root"}))
            .await
            .unwrap_err();
        assert_eq!(err.exit_code(), 5);
    }

    #[tokio::test]
    async fn run_command_env_is_sanitized() {
        let td = tempfile::tempdir().unwrap();
        let c = ctx(&td);
        std::env::set_var("AGENT_API_KEY", "sk-supersecretvalue1234567890");
        let out = RunCommandTool
            .execute(&c, json!({"command": "env"}))
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(!v["stdout"].as_str().unwrap().contains("AGENT_API_KEY"));
        std::env::remove_var("AGENT_API_KEY");
    }
}
