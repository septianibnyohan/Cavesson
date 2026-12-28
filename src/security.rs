//! Security & Trust Model (PRD §4): workspace jail, approval modes, secret redaction.

use crate::error::{HarnessError, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

// ---------------------------------------------------------------------------
// Approval modes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalMode {
    /// read tools auto; apply_patch & run_command require interactive confirmation.
    #[default]
    Safe,
    /// apply_patch auto; run_command auto only when matching the allowlist.
    Trusted,
    /// everything auto (isolated containers only).
    Yolo,
}

impl std::str::FromStr for ApprovalMode {
    type Err = HarnessError;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "safe" => Ok(ApprovalMode::Safe),
            "trusted" => Ok(ApprovalMode::Trusted),
            "yolo" => Ok(ApprovalMode::Yolo),
            other => Err(HarnessError::Config(format!(
                "invalid approval mode '{}' (expected safe|trusted|yolo)",
                other
            ))),
        }
    }
}

impl std::fmt::Display for ApprovalMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ApprovalMode::Safe => "safe",
            ApprovalMode::Trusted => "trusted",
            ApprovalMode::Yolo => "yolo",
        };
        write!(f, "{}", s)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Permission {
    /// Run without asking.
    Allow,
    /// Requires interactive user confirmation.
    Prompt,
}

/// Decide whether a tool call needs confirmation.
///
/// * `read_file` / `list_dir` / `search_code`: always allowed.
/// * `apply_patch`: prompt in `safe`, allow in `trusted`/`yolo`.
/// * `run_command`: prompt in `safe`; in `trusted` allow only when the command
///   matches the configured allowlist; allow in `yolo`.
/// * MCP tools (`mcp__*`): always prompt except in `yolo`.
pub fn permission_for(
    mode: ApprovalMode,
    tool: &str,
    command: Option<&str>,
    allowlist: &[String],
) -> Permission {
    match tool {
        "read_file" | "list_dir" | "search_code" => Permission::Allow,
        "apply_patch" => match mode {
            ApprovalMode::Safe => Permission::Prompt,
            ApprovalMode::Trusted | ApprovalMode::Yolo => Permission::Allow,
        },
        "run_command" => match mode {
            ApprovalMode::Safe => Permission::Prompt,
            ApprovalMode::Trusted => {
                if let Some(cmd) = command {
                    if command_allowed(cmd, allowlist) {
                        Permission::Allow
                    } else {
                        Permission::Prompt
                    }
                } else {
                    Permission::Prompt
                }
            }
            ApprovalMode::Yolo => Permission::Allow,
        },
        t if t.starts_with("mcp__") => match mode {
            ApprovalMode::Yolo => Permission::Allow,
            _ => Permission::Prompt,
        },
        _ => Permission::Prompt,
    }
}

/// True when `command` matches any allowlist entry. Entries are matched as the
/// full command (`"cargo test"`) or as a prefix followed by whitespace
/// (`"cargo test --quiet"`), and the first token must match exactly.
pub fn command_allowed(command: &str, allowlist: &[String]) -> bool {
    let cmd = command.trim();
    allowlist.iter().any(|entry| {
        let e = entry.trim();
        if e.is_empty() {
            return false;
        }
        cmd == e
            || cmd
                .strip_prefix(e)
                .map(|rest| rest.starts_with(' '))
                .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// Workspace jail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct WorkspaceJail {
    root: PathBuf,
}

impl WorkspaceJail {
    pub fn new(repo_root: &Path) -> Result<Self> {
        let root = std::fs::canonicalize(repo_root).map_err(|e| HarnessError::Security {
            code: "WORKSPACE_UNRESOLVABLE".into(),
            msg: format!(
                "cannot canonicalize repo_root {}: {}",
                repo_root.display(),
                e
            ),
        })?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve a relative path and verify the result stays inside `repo_root`.
    ///
    /// Works for files that do not exist yet (e.g. `apply_patch` creating a
    /// file): the deepest existing ancestor is canonicalized and checked, and
    /// any `..` escaping the root is rejected before touching the filesystem.
    pub fn resolve(&self, input: &str) -> Result<PathBuf> {
        if input.trim().is_empty() {
            return Err(HarnessError::security(
                "PATH_OUTSIDE_WORKSPACE",
                "empty path is not allowed",
            ));
        }
        let p = Path::new(input);
        // Accept absolute paths only if they are already inside the root.
        let relative: PathBuf = if p.is_absolute() {
            let canon_guess = self.canonicalize_best_effort(p);
            match canon_guess.strip_prefix(&self.root) {
                Ok(rel) => rel.to_path_buf(),
                Err(_) => {
                    return Err(HarnessError::security(
                        "PATH_OUTSIDE_WORKSPACE",
                        format!(
                            "path '{}' is outside repo_root {}",
                            input,
                            self.root.display()
                        ),
                    ))
                }
            }
        } else {
            p.to_path_buf()
        };

        // Lexically reject escapes before touching the fs.
        let mut depth: i32 = 0;
        for comp in relative.components() {
            match comp {
                Component::ParentDir => {
                    depth -= 1;
                    if depth < 0 {
                        return Err(HarnessError::security(
                            "PATH_OUTSIDE_WORKSPACE",
                            format!("path '{}' escapes repo_root", input),
                        ));
                    }
                }
                Component::Normal(_) => depth += 1,
                Component::CurDir => {}
                Component::RootDir | Component::Prefix(_) => {
                    return Err(HarnessError::security(
                        "PATH_OUTSIDE_WORKSPACE",
                        format!("absolute path '{}' is not allowed", input),
                    ))
                }
            }
        }

        let joined = self.root.join(&relative);
        // Canonicalize the deepest existing ancestor to catch symlink escapes.
        let resolved = self.canonicalize_best_effort(&joined);
        if !resolved.starts_with(&self.root) {
            return Err(HarnessError::security(
                "PATH_OUTSIDE_WORKSPACE",
                format!(
                    "path '{}' resolves to '{}' which is outside repo_root (symlink escape)",
                    input,
                    resolved.display()
                ),
            ));
        }
        Ok(resolved)
    }

    /// Convert an absolute path inside the workspace to a repo-relative string.
    pub fn relative(&self, abs: &Path) -> String {
        abs.strip_prefix(&self.root)
            .unwrap_or(abs)
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn canonicalize_best_effort(&self, p: &Path) -> PathBuf {
        if let Ok(c) = std::fs::canonicalize(p) {
            return c;
        }
        // Walk up until an existing ancestor is found, canonicalize it and
        // re-append the non-existing tail.
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        let mut cur = p.to_path_buf();
        loop {
            if let Ok(c) = std::fs::canonicalize(&cur) {
                let mut out = c;
                for t in tail.iter().rev() {
                    out.push(t);
                }
                return out;
            }
            match (cur.file_name().map(|f| f.to_os_string()), cur.parent()) {
                (Some(name), Some(parent)) => {
                    tail.push(name);
                    cur = parent.to_path_buf();
                }
                _ => return p.to_path_buf(),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Secret redactor
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct SecretRedactor {
    patterns: Vec<(Regex, &'static str)>,
    env_secrets: Vec<(String, String)>,
}

pub const REDACTED: &str = "[REDACTED]";

const SENSITIVE_ENV_HINTS: &[&str] = &[
    "API_KEY",
    "APIKEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PRIVATE_KEY",
    "CREDENTIAL",
];

impl SecretRedactor {
    /// Build a redactor with the built-in secret patterns plus values of
    /// sensitive environment variables currently set in the process.
    pub fn new() -> Self {
        let mut r = Self {
            patterns: builtin_patterns().clone(),
            env_secrets: Vec::new(),
        };
        r.capture_env_secrets();
        r
    }

    /// Build a redactor without scanning the environment (useful in tests).
    pub fn patterns_only() -> Self {
        Self {
            patterns: builtin_patterns().clone(),
            env_secrets: Vec::new(),
        }
    }

    /// Explicitly register a secret value (e.g. API key in use).
    pub fn add_secret(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let v = value.into();
        if v.len() >= 6 {
            self.env_secrets.push((name.into(), v));
        }
    }

    fn capture_env_secrets(&mut self) {
        for (k, v) in std::env::vars() {
            let ku = k.to_ascii_uppercase();
            if SENSITIVE_ENV_HINTS.iter().any(|h| ku.contains(h)) && v.len() >= 8 {
                self.env_secrets.push((k, v));
            }
        }
    }

    /// Redact all known secret patterns and sensitive env values.
    pub fn redact(&self, input: &str) -> String {
        if input.is_empty() {
            return String::new();
        }
        let mut out = input.to_string();
        for (_, v) in &self.env_secrets {
            if out.contains(v.as_str()) {
                out = out.replace(v.as_str(), REDACTED);
            }
        }
        for (re, replacement) in &self.patterns {
            out = re.replace_all(&out, *replacement).into_owned();
        }
        out
    }

    /// Redact every string value inside a JSON document.
    pub fn redact_json(&self, value: &serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::String(s) => serde_json::Value::String(self.redact(s)),
            serde_json::Value::Array(a) => {
                serde_json::Value::Array(a.iter().map(|v| self.redact_json(v)).collect())
            }
            serde_json::Value::Object(o) => serde_json::Value::Object(
                o.iter()
                    .map(|(k, v)| (k.clone(), self.redact_json(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
}

fn builtin_patterns() -> &'static Vec<(Regex, &'static str)> {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let raw = [
            // OpenAI-style secret keys and generic sk- keys
            r"sk-[A-Za-z0-9_\-]{16,}",
            // Anthropic keys
            r"sk-ant-[A-Za-z0-9_\-]{16,}",
            // Bearer tokens
            r"(?i)\bBearer\s+[A-Za-z0-9._\-+/=]{12,}",
            // AWS access key ids
            r"\bAKIA[0-9A-Z]{16}\b",
            // GitHub tokens
            r"\bgh[pousr]_[A-Za-z0-9]{20,}\b",
            // Slack tokens
            r"\bxox[baprs]-[A-Za-z0-9\-]{10,}",
            // Google API keys
            r"\bAIza[0-9A-Za-z_\-]{30,}",
            // JWT tokens
            r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
            // key=value / key: value assignments for names containing KEY/TOKEN/SECRET/PASSWORD
            r#"(?i)\b([A-Z0-9_]*(?:API_KEY|APIKEY|SECRET|TOKEN|PASSWORD|PASSWD)[A-Z0-9_]*)\s*[=:]\s*['"]?[A-Za-z0-9_\-\.\+/=]{8,}['"]?"#,
        ];
        raw.iter()
            .enumerate()
            .map(|(i, p)| {
                let re = Regex::new(p).expect("valid builtin redaction regex");
                // The last pattern is an assignment (`KEY=value`); keep the key name.
                let replacement = if i == raw.len() - 1 { "$1=[REDACTED]" } else { REDACTED };
                (re, replacement)
            })
            .collect()
    })
}

/// Identifier for a value that must never be echoed by tools.
pub fn is_sensitive_env_key(key: &str) -> bool {
    let ku = key.to_ascii_uppercase();
    SENSITIVE_ENV_HINTS.iter().any(|h| ku.contains(h))
}

/// Environment variables that are allowed to be passed to child processes.
pub const BASE_SAFE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "TEMP",
    "TMP",
    "PWD",
    "SYSTEMROOT",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "WINDIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
];

/// Sanitize an environment for a child process: keep only allowlisted base
/// variables plus explicit extras, and never forward harness secrets.
pub fn sanitize_env(
    extra: &[(String, String)],
    redactor: &SecretRedactor,
) -> Vec<(String, String)> {
    let mut keep = HashSet::new();
    for k in BASE_SAFE_ENV {
        keep.insert(k.to_string());
    }
    let mut out = Vec::new();
    for (k, v) in std::env::vars() {
        if keep.contains(&k) && !is_sensitive_env_key(&k) {
            out.push((k, v));
        }
    }
    for (k, v) in extra {
        if is_sensitive_env_key(k) {
            continue;
        }
        out.push((k.clone(), redactor.redact(v)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn jail() -> (tempfile::TempDir, WorkspaceJail) {
        let td = tempfile::tempdir().unwrap();
        fs::create_dir_all(td.path().join("src")).unwrap();
        fs::write(td.path().join("src/a.rs"), "fn main() {}").unwrap();
        let j = WorkspaceJail::new(td.path()).unwrap();
        (td, j)
    }

    #[test]
    fn resolves_relative_inside_root() {
        let (td, j) = jail();
        let p = j.resolve("src/a.rs").unwrap();
        assert_eq!(p, fs::canonicalize(td.path().join("src/a.rs")).unwrap());
        let p2 = j.resolve("src/new_file.rs").unwrap();
        assert!(p2.starts_with(j.root()));
    }

    #[test]
    fn rejects_parent_traversal() {
        let (_td, j) = jail();
        let e = j.resolve("../../etc/passwd").unwrap_err();
        assert_eq!(e.exit_code(), 5);
        assert!(e.to_string().contains("PATH_OUTSIDE_WORKSPACE"));
    }

    #[test]
    fn rejects_absolute_outside() {
        let (_td, j) = jail();
        assert!(j.resolve("/etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape() {
        let (td, j) = jail();
        std::os::unix::fs::symlink("/etc", td.path().join("link")).unwrap();
        let e = j.resolve("link/passwd").unwrap_err();
        assert!(e.to_string().contains("PATH_OUTSIDE_WORKSPACE"));
    }

    #[test]
    fn redacts_common_secrets() {
        let r = SecretRedactor::patterns_only();
        assert_eq!(
            r.redact("key sk-abcdefghijklmnopqrstuvwx"),
            "key [REDACTED]"
        );
        assert_eq!(
            r.redact("Authorization: Bearer abcdef1234567890xyz"),
            "Authorization: [REDACTED]"
        );
        assert_eq!(r.redact("AKIAIOSFODNN7EXAMPLE"), "[REDACTED]");
        assert_eq!(
            r.redact("OPENAI_API_KEY=sk-1234567890abcdefghij"),
            "OPENAI_API_KEY=[REDACTED]"
        );
        assert_eq!(
            r.redact("DB_PASSWORD=hunter2secret"),
            "DB_PASSWORD=[REDACTED]"
        );
        assert_eq!(r.redact("nothing to see"), "nothing to see");
    }

    #[test]
    fn permission_matrix() {
        let allow = vec!["cargo test".to_string(), "cargo build".to_string()];
        assert_eq!(
            permission_for(ApprovalMode::Safe, "apply_patch", None, &allow),
            Permission::Prompt
        );
        assert_eq!(
            permission_for(ApprovalMode::Trusted, "apply_patch", None, &allow),
            Permission::Allow
        );
        assert_eq!(
            permission_for(
                ApprovalMode::Trusted,
                "run_command",
                Some("cargo test --quiet"),
                &allow
            ),
            Permission::Allow
        );
        assert_eq!(
            permission_for(
                ApprovalMode::Trusted,
                "run_command",
                Some("rm -rf /"),
                &allow
            ),
            Permission::Prompt
        );
        assert_eq!(
            permission_for(ApprovalMode::Yolo, "run_command", Some("rm -rf /"), &allow),
            Permission::Allow
        );
        assert_eq!(
            permission_for(ApprovalMode::Safe, "read_file", None, &allow),
            Permission::Allow
        );
    }
}
